use crate::models::*;
use chrono::{Datelike, Duration, Local, NaiveDate};
use rusqlite::{params, params_from_iter, types::Value, Connection};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("Keyring error: {0}")]
    Keyring(String),
    #[error("Revision mismatch on {file}: expected {expected}, found {actual}.")]
    RevisionMismatch {
        file: String,
        expected: i32,
        actual: i32,
    },
    #[error("Invalid input: {0}")]
    InvalidInput(String),
}

fn default_true_bool() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct AppSettings {
    pub custom_shared_coach_directory_path: Option<String>,
    pub execution_mode: ExecutionMode,
    pub uiserver_endpoint_url: Option<String>,
    pub morning_notification_enabled: bool,
    pub daily_brief_notified_date: Option<String>,
    pub daily_brief_date: Option<String>,
    pub daily_brief_text: Option<String>,
    pub daily_brief_had_sleep: bool,
    pub profile_onboarded: bool,
    #[serde(default = "default_true_bool")]
    pub sync_api_keys: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            custom_shared_coach_directory_path: None,
            execution_mode: ExecutionMode::default(),
            uiserver_endpoint_url: None,
            morning_notification_enabled: false,
            daily_brief_notified_date: None,
            daily_brief_date: None,
            daily_brief_text: None,
            daily_brief_had_sleep: false,
            profile_onboarded: false,
            sync_api_keys: true,
        }
    }
}

static APP_DATA_DIR_OVERRIDE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub fn set_app_data_dir_override(path: PathBuf) {
    let _ = APP_DATA_DIR_OVERRIDE.set(path);
}

pub const STORE_MARKER_FILENAME: &str = ".1hz-store";

pub fn validate_custom_shared_dir(raw: &str) -> Result<PathBuf, StorageError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(StorageError::InvalidInput(
            "Custom shared directory path cannot be empty.".to_string(),
        ));
    }
    let pb = PathBuf::from(trimmed);
    if pb
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(StorageError::InvalidInput(
            "Custom shared directory path cannot contain '..'.".to_string(),
        ));
    }
    if pb.parent().is_none() {
        return Err(StorageError::InvalidInput(
            "Custom shared directory cannot be a filesystem root.".to_string(),
        ));
    }
    if let Ok(meta) = fs::symlink_metadata(&pb) {
        if meta.file_type().is_symlink() {
            return Err(StorageError::InvalidInput(
                "Custom shared directory cannot be a symlink.".to_string(),
            ));
        }
    }

    let canon_candidate = fs::canonicalize(&pb).ok();
    if let Some(home) = dirs::home_dir() {
        let canon_home = fs::canonicalize(&home).unwrap_or_else(|_| home.clone());
        if pb == home || canon_candidate.as_ref() == Some(&canon_home) {
            return Err(StorageError::InvalidInput(
                "Custom shared directory cannot be the user home root.".to_string(),
            ));
        }
    }

    #[cfg(unix)]
    {
        let blocked = [
            "/",
            "/System",
            "/Library",
            "/Applications",
            "/usr",
            "/bin",
            "/sbin",
            "/etc",
            "/var",
            "/private",
            "/private/etc",
            "/private/var",
            "/tmp",
            "/Users",
            "/Volumes",
            "/dev",
            "/proc",
            "/sys",
            "/opt",
            "/root",
        ];
        let norm_str = pb.to_string_lossy().trim_end_matches('/').to_string();
        let norm_cmp = if norm_str.is_empty() { "/" } else { norm_str.as_str() };
        for sys_dir in blocked {
            if norm_cmp == sys_dir {
                return Err(StorageError::InvalidInput(format!(
                    "Custom shared directory cannot be system directory '{sys_dir}'."
                )));
            }
            if let (Some(ref c), Ok(cs)) = (&canon_candidate, fs::canonicalize(sys_dir)) {
                if c == &cs {
                    return Err(StorageError::InvalidInput(format!(
                        "Custom shared directory cannot be system directory '{sys_dir}'."
                    )));
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let norm = trimmed.replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
        let blocked_win = [
            "c:\\windows",
            "c:\\program files",
            "c:\\program files (x86)",
            "c:\\programdata",
            "c:\\users",
        ];
        if norm.len() == 2 && norm.ends_with(':') {
            return Err(StorageError::InvalidInput(
                "Custom shared directory cannot be a drive root.".to_string(),
            ));
        }
        for sys_dir in blocked_win {
            if norm == sys_dir {
                return Err(StorageError::InvalidInput(format!(
                    "Custom shared directory cannot be system directory '{sys_dir}'."
                )));
            }
        }
    }

    Ok(pb)
}

pub struct SharedStore {
    root_dir: PathBuf,
}

impl SharedStore {
    pub fn default_base_dir() -> PathBuf {
        if let Some(override_dir) = APP_DATA_DIR_OVERRIDE.get() {
            return override_dir.clone();
        }
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("SplitsCoach")
    }

    pub fn default_coach_dir() -> PathBuf {
        Self::default_base_dir().join("coach")
    }

    pub fn new(override_root: Option<PathBuf>) -> Result<Self, StorageError> {
        let root_dir = override_root.unwrap_or_else(Self::default_coach_dir);
        Self::ensure_subdirectories(&root_dir)?;
        let marker = root_dir.join(STORE_MARKER_FILENAME);
        if !marker.exists() {
            fs::write(&marker, b"1hz-store-v1\n")?;
        }
        Ok(Self { root_dir })
    }

    pub fn open_without_marker_for_test(root_dir: PathBuf) -> Self {
        Self { root_dir }
    }

    fn resolve_safe_path(&self, rel: &str) -> Result<PathBuf, StorageError> {
        let trimmed = rel.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            return Err(StorageError::InvalidInput(
                "Store path cannot be empty.".to_string(),
            ));
        }
        if trimmed.starts_with(['/', '\\']) {
            return Err(StorageError::InvalidInput(format!(
                "Absolute store path '{rel}' is not permitted."
            )));
        }
        let rel_path = Path::new(trimmed);
        let mut normal_components = Vec::new();
        for comp in rel_path.components() {
            match comp {
                Component::Normal(c) => normal_components.push(c),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(StorageError::InvalidInput(format!(
                        "Path traversal or rooted component not permitted in store path '{rel}'."
                    )));
                }
            }
        }
        if normal_components.is_empty() {
            return Err(StorageError::InvalidInput(
                "Store path must reference a file inside the store.".to_string(),
            ));
        }

        let canon_root = fs::canonicalize(&self.root_dir)?;
        let mut cursor = self.root_dir.clone();
        for comp in &normal_components {
            cursor.push(comp);
            if let Ok(meta) = fs::symlink_metadata(&cursor) {
                if meta.file_type().is_symlink() {
                    return Err(StorageError::InvalidInput(format!(
                        "Symlink path '{rel}' is not permitted inside store."
                    )));
                }
            }
        }

        if cursor.exists() {
            let canon_target = fs::canonicalize(&cursor)?;
            if !canon_target.starts_with(&canon_root) {
                return Err(StorageError::InvalidInput(format!(
                    "Resolved store path escapes store root: '{rel}'."
                )));
            }
        } else {
            let mut ancestor = cursor.parent();
            let mut verified = false;
            while let Some(anc) = ancestor {
                if anc.exists() {
                    let canon_anc = fs::canonicalize(anc)?;
                    if !canon_anc.starts_with(&canon_root) {
                        return Err(StorageError::InvalidInput(format!(
                            "Store path parent escapes store root: '{rel}'."
                        )));
                    }
                    verified = true;
                    break;
                }
                ancestor = anc.parent();
            }
            if !verified {
                return Err(StorageError::InvalidInput(format!(
                    "Could not verify store root containment for '{rel}'."
                )));
            }
        }

        Ok(cursor)
    }

    pub fn root(&self) -> &Path {
        &self.root_dir
    }

    pub fn ensure_subdirectories(root: &Path) -> Result<(), StorageError> {
        for sub in ["", "state", "history", "attachments"] {
            let dir = if sub.is_empty() { root.to_path_buf() } else { root.join(sub) };
            fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    pub fn read_text(&self, filename: &str) -> Result<Option<String>, StorageError> {
        let path = self.resolve_safe_path(filename)?;
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some(fs::read_to_string(path)?))
    }

    pub fn write_text_atomic(&self, filename: &str, content: &str) -> Result<(), StorageError> {
        let target = self.resolve_safe_path(filename)?;
        self.backup_if_exists(&target)?;
        Self::atomic_write_bytes(&target, content.as_bytes())
    }

    pub fn read_json<T: DeserializeOwned>(&self, filename: &str) -> Result<Option<T>, StorageError> {
        let path = self.resolve_safe_path(filename)?;
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(path)?;
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    pub fn write_json_atomic<T: Serialize>(&self, filename: &str, value: &T) -> Result<(), StorageError> {
        let target = self.resolve_safe_path(filename)?;
        self.backup_if_exists(&target)?;
        let data = serde_json::to_vec_pretty(value)?;
        Self::atomic_write_bytes(&target, &data)
    }

    /// Loads `plan.json` and, if `covers.to < today`, deterministically rolls it forward
    /// (`CONTRACT.md §2.4`), backing up the prior `plan.json` to `.backups/` and `history/`
    /// before persisting atomically.
    pub fn load_plan_with_auto_rollover(
        &self,
        today: &str,
        now_iso: &str,
    ) -> Result<Option<PlanFile>, StorageError> {
        let Some(plan) = self.read_json::<PlanFile>("plan.json")? else {
            return Ok(None);
        };
        if let Some(rolled) = rollover_plan_if_expired(&plan, today, now_iso) {
            let target = self.root_dir.join("plan.json");
            self.copy_to_backups_if_exists(&target)?;
            self.write_json_atomic("plan.json", &rolled)?;
            return Ok(Some(rolled));
        }
        Ok(Some(plan))
    }

    pub fn reschedule_plan_session(
        &self,
        session_id: &str,
        new_date: &str,
        expected_revision: Option<i32>,
        updated_by: &str,
    ) -> Result<PlanFile, StorageError> {
        let trimmed_date = new_date.trim();
        if trimmed_date.len() != 10
            || NaiveDate::parse_from_str(trimmed_date, "%Y-%m-%d").is_err()
        {
            return Err(StorageError::InvalidInput(format!(
                "Invalid target date '{new_date}' (expected YYYY-MM-DD)."
            )));
        }

        let mut plan = self
            .read_json::<PlanFile>("plan.json")?
            .ok_or_else(|| StorageError::InvalidInput("No active plan.json found.".to_string()))?;

        if let Some(expected) = expected_revision {
            if plan.revision != expected {
                return Err(StorageError::RevisionMismatch {
                    file: "plan.json".to_string(),
                    expected,
                    actual: plan.revision,
                });
            }
        }

        let idx = plan
            .sessions
            .iter()
            .position(|s| s.id == session_id)
            .ok_or_else(|| {
                StorageError::InvalidInput(format!(
                    "Session '{session_id}' not found in plan.json."
                ))
            })?;

        plan.sessions[idx].date = trimmed_date.to_string();
        if trimmed_date < plan.covers.from.as_str() {
            plan.covers.from = trimmed_date.to_string();
        }
        if trimmed_date > plan.covers.to.as_str() {
            plan.covers.to = trimmed_date.to_string();
        }
        plan.sessions
            .sort_by(|a, b| a.date.cmp(&b.date).then_with(|| a.id.cmp(&b.id)));
        plan.revision += 1;
        plan.updated_at = chrono::Utc::now().to_rfc3339();
        plan.updated_by = updated_by.to_string();

        let target = self.root_dir.join("plan.json");
        self.copy_to_backups_if_exists(&target)?;
        self.write_json_atomic("plan.json", &plan)?;
        Ok(plan)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_plan_session(
        &self,
        session_id: &str,
        title: Option<Option<String>>,
        session_type: Option<RunTypology>,
        distance_km: Option<Vec<f64>>,
        duration_min: Option<Vec<f64>>,
        hr_cap_bpm: Option<i32>,
        notes: Option<Option<String>>,
        expected_revision: Option<i32>,
        updated_by: &str,
    ) -> Result<PlanFile, StorageError> {
        let mut plan = self
            .read_json::<PlanFile>("plan.json")?
            .ok_or_else(|| StorageError::InvalidInput("No active plan.json found.".to_string()))?;

        if let Some(expected) = expected_revision {
            if plan.revision != expected {
                return Err(StorageError::RevisionMismatch {
                    file: "plan.json".to_string(),
                    expected,
                    actual: plan.revision,
                });
            }
        }

        let session = plan
            .sessions
            .iter_mut()
            .find(|s| s.id == session_id)
            .ok_or_else(|| {
                StorageError::InvalidInput(format!(
                    "Session '{session_id}' not found in plan.json."
                ))
            })?;

        if let Some(opt_title) = title {
            session.title = opt_title
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty());
        }
        if let Some(next_type) = session_type {
            session.session_type = next_type;
        }
        if let Some(dist) = distance_km {
            session.target.distance_km = dist
                .into_iter()
                .filter(|v| v.is_finite())
                .map(|v| ((v.max(0.0)) * 10.0).round() / 10.0)
                .collect();
        }
        if let Some(dur) = duration_min {
            session.target.duration_min = dur
                .into_iter()
                .filter(|v| v.is_finite())
                .map(|v| v.max(0.0).round())
                .collect();
        }
        if let Some(hr) = hr_cap_bpm {
            session.hr_cap_bpm = hr.clamp(80, 220);
        }
        if let Some(opt_notes) = notes {
            session.notes = opt_notes
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty());
        }

        plan.revision += 1;
        plan.updated_at = chrono::Utc::now().to_rfc3339();
        plan.updated_by = updated_by.to_string();

        let target = self.root_dir.join("plan.json");
        self.copy_to_backups_if_exists(&target)?;
        self.write_json_atomic("plan.json", &plan)?;
        Ok(plan)
    }

    pub fn apply_calendar_action_proposal(
        &self,
        proposal: &CalendarActionProposal,
        expected_revision: Option<i32>,
        updated_by: &str,
    ) -> Result<(PlanFile, bool), StorageError> {
        if proposal.operations.is_empty() {
            return Err(StorageError::InvalidInput(
                "Calendar action proposal contains no operations.".to_string(),
            ));
        }

        let mut plan = self
            .read_json::<PlanFile>("plan.json")?
            .ok_or_else(|| StorageError::InvalidInput("No active plan.json found.".to_string()))?;

        if let Some(expected) = expected_revision {
            if plan.revision != expected {
                return Err(StorageError::RevisionMismatch {
                    file: "plan.json".to_string(),
                    expected,
                    actual: plan.revision,
                });
            }
        }

        let validate_date = |raw: &str| -> Result<String, StorageError> {
            let trimmed = raw.trim();
            if trimmed.len() != 10 || NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").is_err() {
                return Err(StorageError::InvalidInput(format!(
                    "Invalid target date '{raw}' (expected YYYY-MM-DD)."
                )));
            }
            Ok(trimmed.to_string())
        };

        let slugify = |raw: &str| -> String {
            let mut slug = String::new();
            let mut prev_dash = false;
            for ch in raw.chars() {
                if ch.is_ascii_alphanumeric() {
                    slug.push(ch.to_ascii_lowercase());
                    prev_dash = false;
                } else if !prev_dash && !slug.is_empty() {
                    slug.push('-');
                    prev_dash = true;
                }
            }
            let trimmed = slug.trim_matches('-').to_string();
            if trimmed.is_empty() {
                "session".to_string()
            } else {
                trimmed
            }
        };

        let mut pending_outcomes: Vec<OutcomeEntry> = Vec::new();

        for op in &proposal.operations {
            match op.action.trim().to_ascii_lowercase().as_str() {
                "reschedule" => {
                    let sid = op
                        .session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            StorageError::InvalidInput(
                                "Reschedule operation requires session_id.".to_string(),
                            )
                        })?;
                    let target_date = op
                        .new_date
                        .as_deref()
                        .or(op.date.as_deref())
                        .ok_or_else(|| {
                            StorageError::InvalidInput(
                                "Reschedule operation requires new_date.".to_string(),
                            )
                        })?;
                    let valid_date = validate_date(target_date)?;
                    let session = plan
                        .sessions
                        .iter_mut()
                        .find(|s| s.id == sid)
                        .ok_or_else(|| {
                            StorageError::InvalidInput(format!(
                                "Session '{sid}' not found in plan.json."
                            ))
                        })?;
                    session.date = valid_date.clone();
                    if valid_date < plan.covers.from {
                        plan.covers.from = valid_date.clone();
                    }
                    if valid_date > plan.covers.to {
                        plan.covers.to = valid_date;
                    }
                }
                "edit" => {
                    let sid = op
                        .session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            StorageError::InvalidInput(
                                "Edit operation requires session_id.".to_string(),
                            )
                        })?;
                    let opt_new_date = match op.new_date.as_deref().or(op.date.as_deref()) {
                        Some(raw) if !raw.trim().is_empty() => Some(validate_date(raw)?),
                        _ => None,
                    };
                    let session = plan
                        .sessions
                        .iter_mut()
                        .find(|s| s.id == sid)
                        .ok_or_else(|| {
                            StorageError::InvalidInput(format!(
                                "Session '{sid}' not found in plan.json."
                            ))
                        })?;
                    if let Some(ref raw_title) = op.title {
                        let t = raw_title.trim();
                        session.title = if t.is_empty() {
                            None
                        } else {
                            Some(t.to_string())
                        };
                    }
                    if let Some(st) = op.session_type.clone() {
                        session.session_type = st;
                    }
                    if let Some(ref dist) = op.target_distance_km {
                        session.target.distance_km = dist
                            .iter()
                            .copied()
                            .filter(|v| v.is_finite())
                            .map(|v| (v.max(0.0) * 10.0).round() / 10.0)
                            .collect();
                    }
                    if let Some(ref dur) = op.target_duration_min {
                        session.target.duration_min = dur
                            .iter()
                            .copied()
                            .filter(|v| v.is_finite())
                            .map(|v| v.max(0.0).round())
                            .collect();
                    }
                    if let Some(hr) = op.hr_cap_bpm {
                        session.hr_cap_bpm = hr.clamp(80, 220);
                    }
                    if let Some(ref shoes) = op.shoe_constraints {
                        session.shoe_constraints = shoes.clone();
                    }
                    if let Some(ref raw_notes) = op.notes {
                        let n = raw_notes.trim();
                        session.notes = if n.is_empty() {
                            None
                        } else {
                            Some(n.to_string())
                        };
                    }
                    if let Some(ref mod_str) = op.modality {
                        let m = mod_str.trim();
                        session.modality = if m.is_empty() {
                            None
                        } else {
                            Some(m.to_string())
                        };
                    }
                    if let Some(ref purp) = op.purpose {
                        let p = purp.trim();
                        session.purpose = if p.is_empty() {
                            None
                        } else {
                            Some(p.to_string())
                        };
                    }
                    if let Some(rpe) = op.rpe_cap {
                        session.rpe_cap = Some(rpe.clamp(1, 10));
                    }
                    if let Some(valid_date) = opt_new_date {
                        session.date = valid_date.clone();
                        if valid_date < plan.covers.from {
                            plan.covers.from = valid_date.clone();
                        }
                        if valid_date > plan.covers.to {
                            plan.covers.to = valid_date;
                        }
                    }
                }
                "skip" => {
                    let sid = op
                        .session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            StorageError::InvalidInput(
                                "Skip operation requires session_id.".to_string(),
                            )
                        })?;
                    let matched_date = plan
                        .sessions
                        .iter()
                        .find(|s| s.id == sid)
                        .map(|s| s.date.clone());
                    let date = match matched_date {
                        Some(d) => d,
                        None => {
                            let raw_d = op.date.as_deref().ok_or_else(|| {
                                StorageError::InvalidInput(
                                    "Skip operation requires a valid session or date.".to_string(),
                                )
                            })?;
                            validate_date(raw_d)?
                        }
                    };
                    let reason = op
                        .skip_reason
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    pending_outcomes.push(OutcomeEntry {
                        session_id: sid.to_string(),
                        date,
                        outcome: "skipped".to_string(),
                        reason,
                        health_inputs: None,
                        prescription_ref: None,
                    });
                }
                "add" => {
                    let raw_date = op.date.as_deref().or(op.new_date.as_deref()).ok_or_else(|| {
                        StorageError::InvalidInput("Add operation requires date.".to_string())
                    })?;
                    let valid_date = validate_date(raw_date)?;
                    let session_type = op
                        .session_type
                        .clone()
                        .unwrap_or(RunTypology::EasyAerobic);
                    let title = op
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let slug_src = title
                        .as_deref()
                        .unwrap_or_else(|| session_type.display_name());
                    let base_id = format!("{valid_date}-{}", slugify(slug_src));
                    let mut new_id = base_id.clone();
                    let mut suffix = 2usize;
                    while plan.sessions.iter().any(|s| s.id == new_id) {
                        new_id = format!("{base_id}-{suffix}");
                        suffix += 1;
                    }
                    let distance_km = op
                        .target_distance_km
                        .as_ref()
                        .map(|v| {
                            v.iter()
                                .copied()
                                .filter(|x| x.is_finite())
                                .map(|x| (x.max(0.0) * 10.0).round() / 10.0)
                                .collect()
                        })
                        .unwrap_or_default();
                    let duration_min = op
                        .target_duration_min
                        .as_ref()
                        .map(|v| {
                            v.iter()
                                .copied()
                                .filter(|x| x.is_finite())
                                .map(|x| x.max(0.0).round())
                                .collect()
                        })
                        .unwrap_or_default();
                    let hr_cap_bpm = op.hr_cap_bpm.unwrap_or(140).clamp(80, 220);
                    let notes = op
                        .notes
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let modality = op
                        .modality
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let purpose = op
                        .purpose
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    plan.sessions.push(PlanSession {
                        id: new_id,
                        date: valid_date.clone(),
                        session_type,
                        target: PlanTargetRange {
                            duration_min,
                            distance_km,
                        },
                        hr_cap_bpm,
                        shoe_constraints: op.shoe_constraints.clone().unwrap_or_default(),
                        alternatives: Vec::new(),
                        modality,
                        purpose,
                        rpe_cap: op.rpe_cap.map(|r| r.clamp(1, 10)),
                        title,
                        notes,
                    });
                    if valid_date < plan.covers.from {
                        plan.covers.from = valid_date.clone();
                    }
                    if valid_date > plan.covers.to {
                        plan.covers.to = valid_date;
                    }
                }
                "remove" => {
                    let sid = op
                        .session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            StorageError::InvalidInput(
                                "Remove operation requires session_id.".to_string(),
                            )
                        })?;
                    let before = plan.sessions.len();
                    plan.sessions.retain(|s| s.id != sid);
                    if plan.sessions.len() == before {
                        return Err(StorageError::InvalidInput(format!(
                            "Session '{sid}' not found in plan.json."
                        )));
                    }
                }
                other => {
                    return Err(StorageError::InvalidInput(format!(
                        "Unsupported calendar action '{other}'."
                    )));
                }
            }
        }

        plan.sessions
            .sort_by(|a, b| a.date.cmp(&b.date).then_with(|| a.id.cmp(&b.id)));
        let now_iso = chrono::Utc::now().to_rfc3339();
        plan.revision += 1;
        plan.updated_at = now_iso.clone();
        plan.updated_by = updated_by.to_string();

        let target = self.root_dir.join("plan.json");
        self.copy_to_backups_if_exists(&target)?;
        self.write_json_atomic("plan.json", &plan)?;

        let outcomes_updated = !pending_outcomes.is_empty();
        if outcomes_updated {
            let mut outcomes = self
                .read_json::<OutcomesFile>("outcomes.json")?
                .unwrap_or_else(|| OutcomesFile {
                    version: 1,
                    revision: 0,
                    updated_at: now_iso.clone(),
                    updated_by: updated_by.to_string(),
                    entries: Vec::new(),
                });
            for entry in pending_outcomes {
                if let Some(existing) = outcomes
                    .entries
                    .iter_mut()
                    .find(|e| e.session_id == entry.session_id && e.date == entry.date)
                {
                    *existing = entry;
                } else {
                    outcomes.entries.push(entry);
                }
            }
            outcomes.revision += 1;
            outcomes.updated_at = now_iso;
            outcomes.updated_by = updated_by.to_string();
            let outcomes_path = self.root_dir.join("outcomes.json");
            self.copy_to_backups_if_exists(&outcomes_path)?;
            self.write_json_atomic("outcomes.json", &outcomes)?;
        }

        Ok((plan, outcomes_updated))
    }

    pub fn load_athlete_config(&self) -> Result<Option<AthleteConfig>, StorageError> {
        self.read_json("athlete_config.json")
    }

    pub fn save_athlete_config(&self, config: &AthleteConfig) -> Result<(), StorageError> {
        self.write_json_atomic("athlete_config.json", config)
    }

    pub fn append_usage_log(&self, entry: &CoachUsageEntry) -> Result<(), StorageError> {
        let line = format!("{}\n", serde_json::to_string(entry)?);
        let path = self.root_dir.join("coach_usage.log");
        let mut file = fs::OpenOptions::new().create(true).append(true).open(path)?;
        file.write_all(line.as_bytes())?;
        Ok(())
    }

    pub fn load_first_use_state(&self) -> Result<FirstUseFlowState, StorageError> {
        if let Some(existing) = self.read_json::<FirstUseFlowState>("state/first_use_flow.json")? {
            return Ok(existing);
        }
        let has_profile = self
            .read_text("COACH_PROFILE.md")?
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let has_plan = self
            .read_text("TRAINING_PLAN.md")?
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let mut state = FirstUseFlowState::default();
        if has_profile && has_plan {
            state.stage = FirstUseStage::Active;
        }
        Ok(state)
    }

    pub fn save_first_use_state(&self, state: &FirstUseFlowState) -> Result<(), StorageError> {
        let mut next = state.clone();
        next.updated_at = chrono::Utc::now().to_rfc3339();
        let target = self.root_dir.join("state/first_use_flow.json");
        let data = serde_json::to_vec_pretty(&next)?;
        Self::atomic_write_bytes(&target, &data)
    }

    pub fn remove_relative_file(&self, rel: &str) -> Result<(), StorageError> {
        let trimmed = rel.trim().trim_start_matches(['/', '\\']);
        if trimmed.is_empty() || trimmed.contains("..") {
            return Ok(());
        }
        let path = self.root_dir.join(trimmed);
        if path.exists() {
            if let (Ok(canon_root), Ok(canon_target)) =
                (fs::canonicalize(&self.root_dir), fs::canonicalize(&path))
            {
                if !canon_target.starts_with(&canon_root) {
                    return Ok(());
                }
            } else {
                return Ok(());
            }
            fs::remove_file(path)?;
        }
        Ok(())
    }

    pub fn clean_slate_files(&self) -> Result<(), StorageError> {
        let has_marker = self.root_dir.join(STORE_MARKER_FILENAME).exists();
        let has_known_file = ["athlete_config.json", "readiness_state.json", "plan.json"]
            .iter()
            .any(|f| self.root_dir.join(f).exists());
        if !has_marker && !has_known_file {
            return Err(StorageError::InvalidInput(
                "Refusing to wipe directory: missing .1hz-store marker and known 1Hz store files."
                    .to_string(),
            ));
        }

        for rel in [
            "athlete_config.json",
            "COACH_PROFILE.md",
            "TRAINING_PLAN.md",
            "plan.json",
            "readiness_state.json",
            "today_adapted_target.json",
            "gear_inventory.json",
            "outcomes.json",
            "coach_usage.log",
            "ASPI_Training_Log.txt",
            "training_ledger.jsonl",
            "state/first_use_flow.json",
        ] {
            let p = self.root_dir.join(rel);
            if p.exists() {
                let _ = fs::remove_file(&p);
            }
        }
        if let Ok(entries) = fs::read_dir(&self.root_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    let remove = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .map_or(false, |ext| {
                            matches!(
                                ext.to_ascii_lowercase().as_str(),
                                "fit" | "zip" | "md" | "json" | "txt" | "log"
                            )
                        });
                    if remove {
                        let _ = fs::remove_file(&path);
                    }
                }
            }
        }
        let state_dir = self.root_dir.join("state");
        if let Ok(entries) = fs::read_dir(&state_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    let remove = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .map_or(false, |ext| {
                            matches!(
                                ext.to_ascii_lowercase().as_str(),
                                "fit" | "md" | "json" | "txt" | "log"
                            )
                        });
                    if remove {
                        let _ = fs::remove_file(&path);
                    }
                }
            }
        }
        for sub in ["attachments", "history", ".backups", "Activities", "CoachCache"] {
            let dir = self.root_dir.join(sub);
            if dir.exists() {
                let _ = fs::remove_dir_all(&dir);
            }
        }
        Self::ensure_subdirectories(&self.root_dir)?;
        let marker = self.root_dir.join(STORE_MARKER_FILENAME);
        if !marker.exists() {
            let _ = fs::write(&marker, b"1hz-store-v1\n");
        }
        Ok(())
    }

    fn backup_if_exists(&self, target: &Path) -> Result<(), StorageError> {
        if !target.exists() {
            return Ok(());
        }
        let history_dir = self.root_dir.join("history");
        fs::create_dir_all(&history_dir)?;
        let stem = target.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
        let ext = target.extension().and_then(|s| s.to_str()).unwrap_or("");
        let stamp = Local::now().format("%Y-%m-%dT%H%M%S").to_string();
        let backup_name = if ext.is_empty() {
            format!("{stem}.{stamp}")
        } else {
            format!("{stem}.{stamp}.{ext}")
        };
        let bytes = fs::read(target)?;
        Self::atomic_write_bytes(&history_dir.join(backup_name), &bytes)
    }

    fn copy_to_backups_if_exists(&self, target: &Path) -> Result<(), StorageError> {
        if !target.exists() {
            return Ok(());
        }
        let backups_dir = self.root_dir.join(".backups");
        fs::create_dir_all(&backups_dir)?;
        let stem = target.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
        let ext = target.extension().and_then(|s| s.to_str()).unwrap_or("");
        let stamp = Local::now().format("%Y-%m-%dT%H%M%S").to_string();
        let backup_name = if ext.is_empty() {
            format!("{stem}_{stamp}")
        } else {
            format!("{stem}_{stamp}.{ext}")
        };
        let bytes = fs::read(target)?;
        Self::atomic_write_bytes(&backups_dir.join(backup_name), &bytes)
    }

    pub fn write_cloud_synced_bytes(&self, filename: &str, data: &[u8]) -> Result<(), StorageError> {
        let target = self.resolve_safe_path(filename)?;
        self.copy_to_backups_if_exists(&target)?;
        Self::atomic_write_bytes(&target, data)
    }

    pub fn read_bytes_with_mtime(
        &self,
        filename: &str,
    ) -> Result<Option<(Vec<u8>, chrono::DateTime<chrono::Utc>)>, StorageError> {
        let path = self.resolve_safe_path(filename)?;
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(&path)?;
        let modified_utc = fs::metadata(&path)?
            .modified()
            .map(chrono::DateTime::<chrono::Utc>::from)
            .unwrap_or_else(|_| chrono::DateTime::<chrono::Utc>::UNIX_EPOCH);
        Ok(Some((bytes, modified_utc)))
    }

    pub fn atomic_write_bytes(target: &Path, data: &[u8]) -> Result<(), StorageError> {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_name = format!(
            ".{}.tmp.{}",
            target.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
            uuid::Uuid::new_v4()
        );
        let tmp_path = target.with_file_name(tmp_name);
        {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(data)?;
            file.sync_all()?;
        }
        fs::rename(&tmp_path, target)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, serde::Deserialize, Default, PartialEq, Eq)]
pub struct CredentialsFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub garmin_personal_api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gemini_api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_keys_updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_api_keys: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uiserver_auth_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intervals_icu_api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_drive_client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_drive_client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_drive_refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_drive_access_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_drive_token_expiry: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct GoogleDriveCredentials {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub refresh_token: Option<String>,
    pub access_token: Option<String>,
    pub token_expiry: Option<String>,
}

static CREDENTIALS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Debug, Clone, Copy)]
enum CredentialField {
    Garmin,
    Gemini,
    UIServer,
    IntervalsIcu,
}

impl CredentialField {
    fn from_account(account: &str) -> Self {
        match account {
            GARMIN_ACCOUNT => CredentialField::Garmin,
            GEMINI_ACCOUNT => CredentialField::Gemini,
            UISERVER_ACCOUNT => CredentialField::UIServer,
            INTERVALS_ICU_ACCOUNT => CredentialField::IntervalsIcu,
            _ => CredentialField::Gemini,
        }
    }
}

pub struct CredentialStore;

impl CredentialStore {
    pub fn default_credentials_path() -> PathBuf {
        SharedStore::default_base_dir().join("credentials.json")
    }

    fn read_file_unlocked(path: &Path) -> CredentialsFile {
        let Ok(bytes) = fs::read(path) else {
            return CredentialsFile::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    fn write_file_unlocked(path: &Path, creds: &CredentialsFile) -> Result<(), StorageError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
        let data = serde_json::to_vec_pretty(creds)?;
        let tmp_path = path.with_file_name(format!(
            ".{}.tmp.{}",
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("credentials.json"),
            uuid::Uuid::new_v4()
        ));
        {
            #[cfg(unix)]
            let mut file = {
                use std::os::unix::fs::OpenOptionsExt;
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&tmp_path)?
            };
            #[cfg(not(unix))]
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            file.write_all(&data)?;
            file.sync_all()?;
        }
        if fs::rename(&tmp_path, path).is_err() {
            if path.exists() {
                let _ = fs::remove_file(path);
            }
            if let Err(err) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(err.into());
            }
        }

        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            if let Ok(user) = std::env::var("USERNAME") {
                let trimmed = user.trim();
                if !trimmed.is_empty() {
                    let principal = match std::env::var("USERDOMAIN") {
                        Ok(domain) if !domain.trim().is_empty() => {
                            format!("{}\\{}", domain.trim(), trimmed)
                        }
                        _ => trimmed.to_string(),
                    };
                    let grant = format!("{principal}:(R,W)");
                    let sys_root = std::env::var("SystemRoot")
                        .unwrap_or_else(|_| r"C:\Windows".to_string());
                    let icacls_exe = PathBuf::from(sys_root).join("System32").join("icacls.exe");
                    match std::process::Command::new(icacls_exe)
                        .arg(path)
                        .arg("/inheritance:r")
                        .arg("/grant:r")
                        .arg(&grant)
                        .creation_flags(CREATE_NO_WINDOW)
                        .output()
                    {
                        Ok(out) if !out.status.success() => {
                            eprintln!(
                                "[credentials] warning: icacls failed to restrict credentials.json ACL (status: {})",
                                out.status
                            );
                        }
                        Err(err) => {
                            eprintln!(
                                "[credentials] warning: failed to invoke icacls for credentials.json: {err}"
                            );
                        }
                        Ok(_) => {}
                    }
                }
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }

        Ok(())
    }

    fn save_field_at(path: &Path, field: CredentialField, value: &str) -> Result<(), StorageError> {
        let _guard = CREDENTIALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut creds = Self::read_file_unlocked(path);
        let cleaned = value.trim().to_string();
        let opt = if cleaned.is_empty() { None } else { Some(cleaned) };
        let bump_api_keys_ts =
            matches!(field, CredentialField::Garmin | CredentialField::Gemini) && opt.is_some();
        match field {
            CredentialField::Garmin => creds.garmin_personal_api_key = opt,
            CredentialField::Gemini => creds.gemini_api_key = opt,
            CredentialField::UIServer => creds.uiserver_auth_token = opt,
            CredentialField::IntervalsIcu => creds.intervals_icu_api_key = opt,
        }
        if bump_api_keys_ts {
            creds.api_keys_updated_at = Some(chrono::Utc::now().to_rfc3339());
        }
        Self::write_file_unlocked(path, &creds)
    }

    fn read_field_at(path: &Path, field: CredentialField) -> Option<String> {
        let _guard = CREDENTIALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let creds = Self::read_file_unlocked(path);
        let val = match field {
            CredentialField::Garmin => creds.garmin_personal_api_key,
            CredentialField::Gemini => creds.gemini_api_key,
            CredentialField::UIServer => creds.uiserver_auth_token,
            CredentialField::IntervalsIcu => creds.intervals_icu_api_key,
        };
        val.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    fn delete_field_at(path: &Path, field: CredentialField) -> Result<(), StorageError> {
        let _guard = CREDENTIALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if !path.exists() {
            return Ok(());
        }
        let mut creds = Self::read_file_unlocked(path);
        match field {
            CredentialField::Garmin => creds.garmin_personal_api_key = None,
            CredentialField::Gemini => creds.gemini_api_key = None,
            CredentialField::UIServer => creds.uiserver_auth_token = None,
            CredentialField::IntervalsIcu => creds.intervals_icu_api_key = None,
        }
        Self::write_file_unlocked(path, &creds)
    }

    pub fn delete_credentials_file_at(path: &Path) {
        let _guard = CREDENTIALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        let tmp_path = path.with_file_name(format!(
            "{}.tmp",
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("credentials.json")
        ));
        if tmp_path.exists() {
            let _ = fs::remove_file(tmp_path);
        }
    }

    pub fn save_garmin_key_at(path: &Path, value: &str) -> Result<(), StorageError> {
        Self::save_field_at(path, CredentialField::Garmin, value)
    }

    pub fn read_garmin_key_at(path: &Path) -> Option<String> {
        Self::read_field_at(path, CredentialField::Garmin)
    }

    pub fn delete_garmin_key_at(path: &Path) -> Result<(), StorageError> {
        Self::delete_field_at(path, CredentialField::Garmin)
    }

    pub fn save_gemini_key_at(path: &Path, value: &str) -> Result<(), StorageError> {
        Self::save_field_at(path, CredentialField::Gemini, value)
    }

    pub fn read_gemini_key_at(path: &Path) -> Option<String> {
        Self::read_field_at(path, CredentialField::Gemini)
    }

    pub fn delete_gemini_key_at(path: &Path) -> Result<(), StorageError> {
        Self::delete_field_at(path, CredentialField::Gemini)
    }

    pub fn save_uiserver_token_at(path: &Path, value: &str) -> Result<(), StorageError> {
        Self::save_field_at(path, CredentialField::UIServer, value)
    }

    pub fn read_uiserver_token_at(path: &Path) -> Option<String> {
        Self::read_field_at(path, CredentialField::UIServer)
    }

    pub fn delete_uiserver_token_at(path: &Path) -> Result<(), StorageError> {
        Self::delete_field_at(path, CredentialField::UIServer)
    }

    pub fn save_intervals_key_at(path: &Path, value: &str) -> Result<(), StorageError> {
        Self::save_field_at(path, CredentialField::IntervalsIcu, value)
    }

    pub fn read_intervals_key_at(path: &Path) -> Option<String> {
        Self::read_field_at(path, CredentialField::IntervalsIcu)
    }

    pub fn delete_intervals_key_at(path: &Path) -> Result<(), StorageError> {
        Self::delete_field_at(path, CredentialField::IntervalsIcu)
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn read_legacy_keyring(service: &str, account: &str) -> Option<String> {
        let entry = keyring::Entry::new(service, account).ok()?;
        entry
            .get_password()
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    #[cfg(any(target_os = "android", target_os = "ios"))]
    fn read_legacy_keyring(_service: &str, _account: &str) -> Option<String> {
        None
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn delete_legacy_keyring(service: &str, account: &str) {
        if let Ok(entry) = keyring::Entry::new(service, account) {
            let _ = entry.delete_credential();
        }
    }

    #[cfg(any(target_os = "android", target_os = "ios"))]
    fn delete_legacy_keyring(_service: &str, _account: &str) {}

    pub fn save_garmin_key(value: &str) -> Result<(), StorageError> {
        let path = Self::default_credentials_path();
        Self::save_garmin_key_at(&path, value)
    }

    pub fn read_garmin_key() -> Option<String> {
        let path = Self::default_credentials_path();
        if let Some(val) = Self::read_garmin_key_at(&path) {
            return Some(val);
        }
        // One-way legacy migration from Windows Credential Manager into credentials.json
        for svc in [GARMIN_KEYRING_SERVICE, APP_SERVICE] {
            if let Some(legacy) = Self::read_legacy_keyring(svc, GARMIN_ACCOUNT) {
                let _ = Self::save_garmin_key_at(&path, &legacy);
                Self::delete_legacy_keyring(GARMIN_KEYRING_SERVICE, GARMIN_ACCOUNT);
                Self::delete_legacy_keyring(APP_SERVICE, GARMIN_ACCOUNT);
                return Some(legacy);
            }
        }
        None
    }

    pub fn delete_garmin_key() -> Result<(), StorageError> {
        let path = Self::default_credentials_path();
        Self::delete_garmin_key_at(&path)?;
        Self::delete_legacy_keyring(GARMIN_KEYRING_SERVICE, GARMIN_ACCOUNT);
        Self::delete_legacy_keyring(APP_SERVICE, GARMIN_ACCOUNT);
        Ok(())
    }

    pub fn save_gemini_key(value: &str) -> Result<(), StorageError> {
        let path = Self::default_credentials_path();
        Self::save_gemini_key_at(&path, value)
    }

    pub fn read_gemini_key() -> Option<String> {
        let path = Self::default_credentials_path();
        if let Some(val) = Self::read_gemini_key_at(&path) {
            return Some(val);
        }
        if let Some(legacy) = Self::read_legacy_keyring(APP_SERVICE, GEMINI_ACCOUNT) {
            let _ = Self::save_gemini_key_at(&path, &legacy);
            Self::delete_legacy_keyring(APP_SERVICE, GEMINI_ACCOUNT);
            return Some(legacy);
        }
        None
    }

    pub fn delete_gemini_key() -> Result<(), StorageError> {
        let path = Self::default_credentials_path();
        Self::delete_gemini_key_at(&path)?;
        Self::delete_legacy_keyring(APP_SERVICE, GEMINI_ACCOUNT);
        Ok(())
    }

    pub fn save_uiserver_token(value: &str) -> Result<(), StorageError> {
        let path = Self::default_credentials_path();
        Self::save_uiserver_token_at(&path, value)
    }

    pub fn read_uiserver_token() -> Option<String> {
        let path = Self::default_credentials_path();
        if let Some(val) = Self::read_uiserver_token_at(&path) {
            return Some(val);
        }
        if let Some(legacy) = Self::read_legacy_keyring(APP_SERVICE, UISERVER_ACCOUNT) {
            let _ = Self::save_uiserver_token_at(&path, &legacy);
            Self::delete_legacy_keyring(APP_SERVICE, UISERVER_ACCOUNT);
            return Some(legacy);
        }
        None
    }

    pub fn delete_uiserver_token() -> Result<(), StorageError> {
        let path = Self::default_credentials_path();
        Self::delete_uiserver_token_at(&path)?;
        Self::delete_legacy_keyring(APP_SERVICE, UISERVER_ACCOUNT);
        Ok(())
    }

    pub fn save_intervals_key(value: &str) -> Result<(), StorageError> {
        let path = Self::default_credentials_path();
        Self::save_intervals_key_at(&path, value)
    }

    pub fn read_intervals_key() -> Option<String> {
        let path = Self::default_credentials_path();
        Self::read_intervals_key_at(&path)
    }

    pub fn delete_intervals_key() -> Result<(), StorageError> {
        let path = Self::default_credentials_path();
        Self::delete_intervals_key_at(&path)
    }

    pub fn save_secret(_service: &str, account: &str, value: &str) -> Result<(), StorageError> {
        match CredentialField::from_account(account) {
            CredentialField::Garmin => Self::save_garmin_key(value),
            CredentialField::Gemini => Self::save_gemini_key(value),
            CredentialField::UIServer => Self::save_uiserver_token(value),
            CredentialField::IntervalsIcu => Self::save_intervals_key(value),
        }
    }

    pub fn read_secret(_service: &str, account: &str) -> Option<String> {
        match CredentialField::from_account(account) {
            CredentialField::Garmin => Self::read_garmin_key(),
            CredentialField::Gemini => Self::read_gemini_key(),
            CredentialField::UIServer => Self::read_uiserver_token(),
            CredentialField::IntervalsIcu => Self::read_intervals_key(),
        }
    }

    pub fn delete_secret(_service: &str, account: &str) -> Result<(), StorageError> {
        match CredentialField::from_account(account) {
            CredentialField::Garmin => Self::delete_garmin_key(),
            CredentialField::Gemini => Self::delete_gemini_key(),
            CredentialField::UIServer => Self::delete_uiserver_token(),
            CredentialField::IntervalsIcu => Self::delete_intervals_key(),
        }
    }

    pub fn clear_all() -> Result<(), StorageError> {
        Self::delete_credentials_file_at(&Self::default_credentials_path());
        Self::delete_legacy_keyring(GARMIN_KEYRING_SERVICE, GARMIN_ACCOUNT);
        Self::delete_legacy_keyring(APP_SERVICE, GARMIN_ACCOUNT);
        Self::delete_legacy_keyring(APP_SERVICE, GEMINI_ACCOUNT);
        Self::delete_legacy_keyring(APP_SERVICE, UISERVER_ACCOUNT);
        Ok(())
    }

    pub fn save_google_drive_client_config_at(
        path: &Path,
        client_id: &str,
        client_secret: Option<&str>,
    ) -> Result<(), StorageError> {
        let _guard = CREDENTIALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut creds = Self::read_file_unlocked(path);
        let id_trimmed = client_id.trim().to_string();
        creds.google_drive_client_id = if id_trimmed.is_empty() {
            None
        } else {
            Some(id_trimmed)
        };
        if let Some(secret) = client_secret {
            let s_trimmed = secret.trim().to_string();
            creds.google_drive_client_secret = if s_trimmed.is_empty() {
                None
            } else {
                Some(s_trimmed)
            };
        }
        Self::write_file_unlocked(path, &creds)
    }

    pub fn save_google_drive_client_config(
        client_id: &str,
        client_secret: Option<&str>,
    ) -> Result<(), StorageError> {
        let path = Self::default_credentials_path();
        Self::save_google_drive_client_config_at(&path, client_id, client_secret)
    }

    pub fn save_google_drive_tokens_at(
        path: &Path,
        refresh_token: Option<&str>,
        access_token: &str,
        token_expiry_iso: &str,
    ) -> Result<(), StorageError> {
        let _guard = CREDENTIALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut creds = Self::read_file_unlocked(path);
        if let Some(rt) = refresh_token {
            let rt_trimmed = rt.trim().to_string();
            if !rt_trimmed.is_empty() {
                creds.google_drive_refresh_token = Some(rt_trimmed);
            }
        }
        let at_trimmed = access_token.trim().to_string();
        creds.google_drive_access_token = if at_trimmed.is_empty() {
            None
        } else {
            Some(at_trimmed)
        };
        let exp_trimmed = token_expiry_iso.trim().to_string();
        creds.google_drive_token_expiry = if exp_trimmed.is_empty() {
            None
        } else {
            Some(exp_trimmed)
        };
        Self::write_file_unlocked(path, &creds)
    }

    pub fn save_google_drive_tokens(
        refresh_token: Option<&str>,
        access_token: &str,
        token_expiry_iso: &str,
    ) -> Result<(), StorageError> {
        let path = Self::default_credentials_path();
        Self::save_google_drive_tokens_at(&path, refresh_token, access_token, token_expiry_iso)
    }

    pub fn read_google_drive_credentials_at(path: &Path) -> GoogleDriveCredentials {
        let _guard = CREDENTIALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let creds = Self::read_file_unlocked(path);
        let clean = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        GoogleDriveCredentials {
            client_id: clean(creds.google_drive_client_id),
            client_secret: clean(creds.google_drive_client_secret),
            refresh_token: clean(creds.google_drive_refresh_token),
            access_token: clean(creds.google_drive_access_token),
            token_expiry: clean(creds.google_drive_token_expiry),
        }
    }

    pub fn read_google_drive_credentials() -> GoogleDriveCredentials {
        let path = Self::default_credentials_path();
        Self::read_google_drive_credentials_at(&path)
    }

    pub fn clear_google_drive_tokens_at(path: &Path) -> Result<(), StorageError> {
        let _guard = CREDENTIALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if !path.exists() {
            return Ok(());
        }
        let mut creds = Self::read_file_unlocked(path);
        creds.google_drive_refresh_token = None;
        creds.google_drive_access_token = None;
        creds.google_drive_token_expiry = None;
        Self::write_file_unlocked(path, &creds)
    }

    pub fn clear_google_drive_tokens() -> Result<(), StorageError> {
        let path = Self::default_credentials_path();
        Self::clear_google_drive_tokens_at(&path)
    }

    pub fn clear_all_google_drive_credentials_at(path: &Path) -> Result<(), StorageError> {
        let _guard = CREDENTIALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if !path.exists() {
            return Ok(());
        }
        let mut creds = Self::read_file_unlocked(path);
        creds.google_drive_client_id = None;
        creds.google_drive_client_secret = None;
        creds.google_drive_refresh_token = None;
        creds.google_drive_access_token = None;
        creds.google_drive_token_expiry = None;
        Self::write_file_unlocked(path, &creds)
    }

    pub fn clear_all_google_drive_credentials() -> Result<(), StorageError> {
        let path = Self::default_credentials_path();
        Self::clear_all_google_drive_credentials_at(&path)
    }

    pub fn read_api_keys_bundle_at(
        path: &Path,
    ) -> (Option<String>, Option<String>, Option<String>) {
        let _guard = CREDENTIALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let creds = Self::read_file_unlocked(path);
        let clean = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        (
            clean(creds.garmin_personal_api_key),
            clean(creds.gemini_api_key),
            clean(creds.api_keys_updated_at),
        )
    }

    pub fn set_api_keys_updated_at_at(
        path: &Path,
        updated_at_iso: &str,
    ) -> Result<(), StorageError> {
        let _guard = CREDENTIALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut creds = Self::read_file_unlocked(path);
        let cleaned = updated_at_iso.trim().to_string();
        creds.api_keys_updated_at = if cleaned.is_empty() {
            None
        } else {
            Some(cleaned)
        };
        Self::write_file_unlocked(path, &creds)
    }

    pub fn hydrate_api_keys_at(
        path: &Path,
        garmin: Option<&str>,
        gemini: Option<&str>,
        updated_at_iso: &str,
    ) -> Result<bool, StorageError> {
        let _guard = CREDENTIALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut creds = Self::read_file_unlocked(path);
        let mut changed = false;

        if let Some(g) = garmin.map(str::trim).filter(|s| !s.is_empty()) {
            if creds.garmin_personal_api_key.as_deref() != Some(g) {
                creds.garmin_personal_api_key = Some(g.to_string());
                changed = true;
            }
        }
        if let Some(gem) = gemini.map(str::trim).filter(|s| !s.is_empty()) {
            if creds.gemini_api_key.as_deref() != Some(gem) {
                creds.gemini_api_key = Some(gem.to_string());
                changed = true;
            }
        }

        let cleaned_ts = updated_at_iso.trim();
        let ts_changed = if !cleaned_ts.is_empty() {
            let differs = creds.api_keys_updated_at.as_deref() != Some(cleaned_ts);
            if differs {
                creds.api_keys_updated_at = Some(cleaned_ts.to_string());
            }
            differs
        } else {
            false
        };

        if changed || ts_changed {
            Self::write_file_unlocked(path, &creds)?;
        }
        Ok(changed)
    }

    pub fn read_sync_api_keys_at(path: &Path) -> bool {
        let _guard = CREDENTIALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let creds = Self::read_file_unlocked(path);
        creds.sync_api_keys.unwrap_or(true)
    }

    pub fn read_sync_api_keys() -> bool {
        let path = Self::default_credentials_path();
        Self::read_sync_api_keys_at(&path)
    }

    pub fn set_sync_api_keys_at(path: &Path, enabled: bool) -> Result<(), StorageError> {
        let _guard = CREDENTIALS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut creds = Self::read_file_unlocked(path);
        creds.sync_api_keys = Some(enabled);
        Self::write_file_unlocked(path, &creds)
    }

    pub fn set_sync_api_keys(enabled: bool) -> Result<(), StorageError> {
        let path = Self::default_credentials_path();
        Self::set_sync_api_keys_at(&path, enabled)
    }
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct ActivitiesPage {
    pub activities: Vec<ActivityRecord>,
    pub total_count: usize,
    pub has_more: bool,
}

fn map_activity_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ActivityRecord> {
    let hyrox_opt: Option<i64> = r.get(13)?;
    let post_run_str: Option<String> = r.get(14)?;
    let is_pr_opt: Option<i64> = r.get(17)?;
    Ok(ActivityRecord {
        garmin_id: r.get(0)?,
        name: r.get(1)?,
        type_key: r.get(2)?,
        start_iso: r.get(3)?,
        distance_m: r.get(4)?,
        duration_sec: r.get(5)?,
        moving_duration_sec: r.get(6)?,
        elevation_gain_m: r.get(7)?,
        average_hr: r.get(8)?,
        max_hr: r.get(9)?,
        cadence_spm: r.get(10)?,
        training_load: r.get(11)?,
        shoe_name: r.get(12)?,
        is_hyrox: hyrox_opt.map(|v| v != 0),
        post_run_context: post_run_str.and_then(|s| serde_json::from_str(&s).ok()),
        fit_temp_source: r.get(15)?,
        garmin_notes: r.get(16)?,
        is_pr: is_pr_opt.map(|v| v != 0),
        start_latitude: r.get(18)?,
        start_longitude: r.get(19)?,
        average_power_w: r.get(20)?,
        gear_uuid: r.get(21)?,
    })
}

pub struct Database {
    conn: Mutex<Connection>,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
        let _ = conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;");
        let db = Self { conn: Mutex::new(conn) };
        db.migrate()?;
        Ok(db)
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        let db = Self { conn: Mutex::new(conn) };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<(), StorageError> {
        self.conn.lock().unwrap().execute_batch(
            "CREATE TABLE IF NOT EXISTS activities (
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
                gear_uuid TEXT,
                start_latitude REAL,
                start_longitude REAL,
                average_power_w REAL
            );
            CREATE TABLE IF NOT EXISTS days (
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
                hrv_baseline_high INTEGER,
                sleep_need_minutes INTEGER,
                sleep_baseline_minutes INTEGER,
                sleep_awake_count INTEGER,
                sleep_avg_hr REAL,
                sleep_stress REAL,
                sleep_respiration_avg REAL,
                sleep_respiration_low REAL,
                sleep_respiration_high REAL,
                sleep_quality TEXT,
                hrv_last_night_5min_high INTEGER
            );
            CREATE TABLE IF NOT EXISTS briefings (
                date TEXT PRIMARY KEY,
                headline TEXT NOT NULL,
                body TEXT NOT NULL,
                action_cue TEXT NOT NULL,
                model_id TEXT NOT NULL,
                thinking_level TEXT NOT NULL,
                had_sleep INTEGER NOT NULL DEFAULT 0,
                generated_at TEXT NOT NULL,
                updated_at TEXT
            );
            CREATE TABLE IF NOT EXISTS fit_tracks (
                garmin_id INTEGER PRIMARY KEY,
                track_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS user_profile (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                athlete_type TEXT NOT NULL DEFAULT 'runner',
                onboarding_completed INTEGER NOT NULL DEFAULT 0,
                runner_config_json TEXT NOT NULL DEFAULT '{}',
                hyrox_config_json TEXT NOT NULL DEFAULT '{}'
            );
            CREATE TABLE IF NOT EXISTS weight_entries (
                timestamp_epoch_sec INTEGER PRIMARY KEY,
                timestamp_iso TEXT NOT NULL,
                weight_kg REAL NOT NULL,
                body_fat_pct REAL,
                body_water_pct REAL,
                muscle_mass_kg REAL,
                source TEXT NOT NULL DEFAULT 'garmin_scale'
            );
            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS chat_messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                role TEXT NOT NULL,
                text TEXT NOT NULL,
                display_text TEXT,
                hidden_in_ui INTEGER NOT NULL DEFAULT 0,
                stage_label TEXT,
                anchor_id TEXT,
                is_stage3_audit INTEGER NOT NULL DEFAULT 0,
                proposals_json TEXT,
                calendar_action_proposals_json TEXT,
                created_at TEXT NOT NULL
            );",
        )?;
        let conn = self.conn.lock().unwrap();
        let _ = conn.execute("ALTER TABLE briefings ADD COLUMN updated_at TEXT", []);
        let _ = conn.execute("ALTER TABLE chat_messages ADD COLUMN display_text TEXT", []);
        let _ = conn.execute(
            "ALTER TABLE chat_messages ADD COLUMN calendar_action_proposals_json TEXT",
            [],
        );
        // Backwards-compatible column additions on existing databases
        let _ = conn.execute("ALTER TABLE activities ADD COLUMN is_hyrox INTEGER", []);
        let _ = conn.execute("ALTER TABLE activities ADD COLUMN post_run_context_json TEXT", []);
        let _ = conn.execute("ALTER TABLE activities ADD COLUMN fit_temp_source TEXT", []);
        let _ = conn.execute("ALTER TABLE activities ADD COLUMN garmin_notes TEXT", []);
        let _ = conn.execute("ALTER TABLE activities ADD COLUMN is_pr INTEGER", []);
        let _ = conn.execute("ALTER TABLE activities ADD COLUMN start_latitude REAL", []);
        let _ = conn.execute("ALTER TABLE activities ADD COLUMN start_longitude REAL", []);
        let _ = conn.execute("ALTER TABLE activities ADD COLUMN average_power_w REAL", []);
        let _ = conn.execute("ALTER TABLE activities ADD COLUMN gear_uuid TEXT", []);

        for col_sql in [
            "ALTER TABLE days ADD COLUMN sleep_duration_sec INTEGER",
            "ALTER TABLE days ADD COLUMN sleep_start TEXT",
            "ALTER TABLE days ADD COLUMN sleep_end TEXT",
            "ALTER TABLE days ADD COLUMN sleep_deep_sec INTEGER",
            "ALTER TABLE days ADD COLUMN sleep_light_sec INTEGER",
            "ALTER TABLE days ADD COLUMN sleep_rem_sec INTEGER",
            "ALTER TABLE days ADD COLUMN sleep_awake_sec INTEGER",
            "ALTER TABLE days ADD COLUMN body_battery_low INTEGER",
            "ALTER TABLE days ADD COLUMN body_battery_charged INTEGER",
            "ALTER TABLE days ADD COLUMN body_battery_drained INTEGER",
            "ALTER TABLE days ADD COLUMN body_battery_series_json TEXT",
            "ALTER TABLE days ADD COLUMN hrv_weekly_avg INTEGER",
            "ALTER TABLE days ADD COLUMN hrv_baseline_low INTEGER",
            "ALTER TABLE days ADD COLUMN hrv_baseline_high INTEGER",
            "ALTER TABLE days ADD COLUMN sleep_need_minutes INTEGER",
            "ALTER TABLE days ADD COLUMN sleep_baseline_minutes INTEGER",
            "ALTER TABLE days ADD COLUMN sleep_awake_count INTEGER",
            "ALTER TABLE days ADD COLUMN sleep_avg_hr REAL",
            "ALTER TABLE days ADD COLUMN sleep_stress REAL",
            "ALTER TABLE days ADD COLUMN sleep_respiration_avg REAL",
            "ALTER TABLE days ADD COLUMN sleep_respiration_low REAL",
            "ALTER TABLE days ADD COLUMN sleep_respiration_high REAL",
            "ALTER TABLE days ADD COLUMN sleep_quality TEXT",
            "ALTER TABLE days ADD COLUMN hrv_last_night_5min_high INTEGER",
        ] {
            let _ = conn.execute(col_sql, []);
        }

        let _ = conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('global_model_id', ?1)",
            params![DEFAULT_GEMINI_MODEL_ID],
        );
        let _ = conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('global_thinking_level', ?1)",
            params![DEFAULT_GEMINI_THINKING_LEVEL],
        );

        let has_profile: i64 = conn.query_row(
            "SELECT COUNT(*) FROM user_profile WHERE id = 1",
            [],
            |r| r.get(0),
        )?;
        if has_profile == 0 {
            let act_count: i64 = conn.query_row("SELECT COUNT(*) FROM activities", [], |r| r.get(0))?;
            let onboarding = if act_count > 0 { 1 } else { 0 };
            conn.execute(
                "INSERT INTO user_profile (id, athlete_type, onboarding_completed, runner_config_json, hyrox_config_json)
                 VALUES (1, 'runner', ?1, '{}', '{}')",
                params![onboarding],
            )?;
        }
        Ok(())
    }

    pub fn get_user_profile(&self) -> Result<UserProfile, StorageError> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT athlete_type, onboarding_completed, runner_config_json, hyrox_config_json
             FROM user_profile WHERE id = 1 LIMIT 1",
            [],
            |r| {
                let type_str: String = r.get(0)?;
                let onboarded: i64 = r.get(1)?;
                let runner_json: String = r.get(2)?;
                let hyrox_json: String = r.get(3)?;
                Ok(UserProfile {
                    athlete_type: AthleteType::from_str_lossy(&type_str),
                    onboarding_completed: onboarded != 0,
                    runner_config: serde_json::from_str(&runner_json).unwrap_or_default(),
                    hyrox_config: serde_json::from_str(&hyrox_json).unwrap_or_default(),
                })
            },
        )
        .map_err(StorageError::from)
    }

    pub fn save_user_profile(&self, profile: &UserProfile) -> Result<(), StorageError> {
        let runner_json = serde_json::to_string(&profile.runner_config)?;
        let hyrox_json = serde_json::to_string(&profile.hyrox_config)?;
        self.conn.lock().unwrap().execute(
            "INSERT INTO user_profile (id, athlete_type, onboarding_completed, runner_config_json, hyrox_config_json)
             VALUES (1, ?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET
                athlete_type = excluded.athlete_type,
                onboarding_completed = excluded.onboarding_completed,
                runner_config_json = excluded.runner_config_json,
                hyrox_config_json = excluded.hyrox_config_json",
            params![
                profile.athlete_type.as_str(),
                if profile.onboarding_completed { 1 } else { 0 },
                runner_json,
                hyrox_json
            ],
        )?;
        Ok(())
    }

    pub fn set_activity_hyrox(&self, garmin_id: i64, is_hyrox: bool) -> Result<(), StorageError> {
        self.conn.lock().unwrap().execute(
            "UPDATE activities SET is_hyrox = ?1 WHERE garmin_id = ?2",
            params![if is_hyrox { 1 } else { 0 }, garmin_id],
        )?;
        Ok(())
    }

    pub fn save_post_run_context(&self, garmin_id: i64, ctx: &PostRunContext) -> Result<(), StorageError> {
        let json = serde_json::to_string(ctx)?;
        self.conn.lock().unwrap().execute(
            "UPDATE activities SET post_run_context_json = ?1 WHERE garmin_id = ?2",
            params![json, garmin_id],
        )?;
        Ok(())
    }

    pub fn replace_chat_messages(&self, messages: &[StoredChatMessage]) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM chat_messages", [])?;
        let now = chrono::Utc::now().to_rfc3339();
        for msg in messages {
            let proposals_json = if msg.proposals.is_empty() {
                None
            } else {
                Some(serde_json::to_string(&msg.proposals)?)
            };
            let calendar_proposals_json = if msg.calendar_action_proposals.is_empty() {
                None
            } else {
                Some(serde_json::to_string(&msg.calendar_action_proposals)?)
            };
            tx.execute(
                "INSERT INTO chat_messages (role, text, display_text, hidden_in_ui, stage_label, anchor_id, is_stage3_audit, proposals_json, calendar_action_proposals_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    msg.role,
                    msg.text,
                    msg.display_text,
                    if msg.hidden_in_ui { 1 } else { 0 },
                    msg.stage_label,
                    msg.anchor_id,
                    if msg.is_stage3_audit { 1 } else { 0 },
                    proposals_json,
                    calendar_proposals_json,
                    now,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_chat_messages(&self) -> Result<Vec<StoredChatMessage>, StorageError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT role, text, display_text, hidden_in_ui, stage_label, anchor_id, is_stage3_audit, proposals_json, calendar_action_proposals_json
             FROM chat_messages
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let hidden_int: i64 = r.get(3)?;
            let stage3_int: i64 = r.get(6)?;
            let proposals_str: Option<String> = r.get(7)?;
            let proposals = proposals_str
                .and_then(|s| serde_json::from_str::<Vec<CoachUpdateProposal>>(&s).ok())
                .unwrap_or_default();
            let cal_proposals_str: Option<String> = r.get(8)?;
            let calendar_action_proposals = cal_proposals_str
                .and_then(|s| serde_json::from_str::<Vec<CalendarActionProposal>>(&s).ok())
                .unwrap_or_default();
            Ok(StoredChatMessage {
                role: r.get(0)?,
                text: r.get(1)?,
                display_text: r.get(2)?,
                hidden_in_ui: hidden_int != 0,
                stage_label: r.get(4)?,
                anchor_id: r.get(5)?,
                is_stage3_audit: stage3_int != 0,
                proposals,
                calendar_action_proposals,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn dismiss_calendar_action_proposal(&self, proposal_id: &str) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, calendar_action_proposals_json
                 FROM chat_messages
                 WHERE calendar_action_proposals_json IS NOT NULL",
            )?;
            let mapped = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            mapped.filter_map(Result::ok).collect()
        };
        for (row_id, raw_json) in rows {
            if let Ok(mut list) = serde_json::from_str::<Vec<CalendarActionProposal>>(&raw_json) {
                let mut changed = false;
                for item in &mut list {
                    if item.id == proposal_id {
                        item.status = "dismissed".to_string();
                        changed = true;
                    }
                }
                if changed {
                    let updated_json = serde_json::to_string(&list)?;
                    tx.execute(
                        "UPDATE chat_messages SET calendar_action_proposals_json = ?1 WHERE id = ?2",
                        params![updated_json, row_id],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn clear_chat_messages(&self) -> Result<(), StorageError> {
        self.conn.lock().unwrap().execute("DELETE FROM chat_messages", [])?;
        Ok(())
    }

    pub fn set_activity_fit_temp_source(&self, garmin_id: i64, temp_source: &str) -> Result<(), StorageError> {
        self.conn.lock().unwrap().execute(
            "UPDATE activities SET fit_temp_source = ?1 WHERE garmin_id = ?2",
            params![temp_source, garmin_id],
        )?;
        Ok(())
    }

    pub fn clean_slate_reset(&self) -> Result<(), StorageError> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(
            "DELETE FROM activities;
             DELETE FROM days;
             DELETE FROM fit_tracks;
             DELETE FROM weight_entries;
             DELETE FROM settings;",
        )?;
        let optional_tables: Vec<String> = {
            let mut stmt = conn.prepare(
                "SELECT name FROM sqlite_master WHERE type='table' AND name IN ('briefings', 'chat_messages')",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.filter_map(Result::ok).collect()
        };
        for table in optional_tables {
            conn.execute(&format!("DELETE FROM {table}"), [])?;
        }
        conn.execute(
            "INSERT INTO user_profile (id, athlete_type, onboarding_completed, runner_config_json, hyrox_config_json)
             VALUES (1, 'runner', 0, '{}', '{}')
             ON CONFLICT(id) DO UPDATE SET
                athlete_type = 'runner',
                onboarding_completed = 0,
                runner_config_json = '{}',
                hyrox_config_json = '{}'",
            [],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('global_model_id', ?1)",
            params![DEFAULT_GEMINI_MODEL_ID],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('global_thinking_level', ?1)",
            params![DEFAULT_GEMINI_THINKING_LEVEL],
        )?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>, StorageError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT value FROM settings WHERE key = ?1 LIMIT 1")?;
        let mut rows = stmt.query_map(params![key], |r| r.get::<_, String>(0))?;
        match rows.next() {
            Some(row) => Ok(Some(row?)),
            None => Ok(None),
        }
    }

    pub fn set_setting(&self, key: &str, value: Option<&str>) -> Result<(), StorageError> {
        let conn = self.conn.lock().unwrap();
        match value.map(str::trim).filter(|s| !s.is_empty()) {
            Some(val) => {
                conn.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![key, val],
                )?;
            }
            None => {
                conn.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
            }
        }
        Ok(())
    }

    pub fn get_morning_notification_config(
        &self,
    ) -> Result<crate::scheduler::MorningNotificationConfig, StorageError> {
        let enabled = match self
            .get_setting(crate::scheduler::MORNING_NOTIFICATION_ENABLED_KEY)?
            .as_deref()
        {
            Some("false") => false,
            _ => true,
        };
        let time_hhmm = match self.get_setting(crate::scheduler::MORNING_NOTIFICATION_TIME_KEY)? {
            Some(raw) if crate::scheduler::parse_hhmm(&raw).is_some() => {
                let (h, m) = crate::scheduler::parse_hhmm(&raw).unwrap();
                format!("{h:02}:{m:02}")
            }
            _ => crate::scheduler::DEFAULT_MORNING_NOTIFICATION_TIME.to_string(),
        };
        let last_sent_date =
            self.get_setting(crate::scheduler::MORNING_NOTIFICATION_LAST_SENT_DATE_KEY)?;
        Ok(crate::scheduler::MorningNotificationConfig {
            enabled,
            time_hhmm,
            last_sent_date,
        })
    }

    pub fn save_morning_notification_config(
        &self,
        enabled: bool,
        time_hhmm: &str,
    ) -> Result<crate::scheduler::MorningNotificationConfig, StorageError> {
        let (h, m) = crate::scheduler::parse_hhmm(time_hhmm).ok_or_else(|| {
            StorageError::InvalidInput(format!(
                "Invalid notification time '{time_hhmm}' (expected HH:mm 24h)."
            ))
        })?;
        let canonical = format!("{h:02}:{m:02}");
        self.set_setting(
            crate::scheduler::MORNING_NOTIFICATION_ENABLED_KEY,
            Some(if enabled { "true" } else { "false" }),
        )?;
        self.set_setting(
            crate::scheduler::MORNING_NOTIFICATION_TIME_KEY,
            Some(&canonical),
        )?;
        self.get_morning_notification_config()
    }

    pub fn set_morning_notification_last_sent_date(
        &self,
        date: Option<&str>,
    ) -> Result<(), StorageError> {
        self.set_setting(
            crate::scheduler::MORNING_NOTIFICATION_LAST_SENT_DATE_KEY,
            date,
        )
    }

    pub fn load_model_settings(&self) -> Result<ModelSettings, StorageError> {
        let global_model_id = self
            .get_setting("global_model_id")?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_GEMINI_MODEL_ID.to_string());
        let global_thinking_level = self
            .get_setting("global_thinking_level")?
            .and_then(|s| ThinkingLevel::from_str_lossy(&s))
            .unwrap_or(ThinkingLevel::Medium);
        let coach_model_override_id = self
            .get_setting("coach_model_override_id")?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let coach_thinking_override = self
            .get_setting("coach_thinking_override")?
            .and_then(|s| ThinkingLevel::from_str_lossy(&s));
        Ok(ModelSettings {
            global_model_id,
            global_thinking_level,
            coach_model_override_id,
            coach_thinking_override,
        })
    }

    pub fn save_global_model_settings(
        &self,
        model_id: &str,
        thinking_level: ThinkingLevel,
    ) -> Result<ModelSettings, StorageError> {
        let trimmed = model_id.trim();
        let resolved_id = if trimmed.is_empty() {
            DEFAULT_GEMINI_MODEL_ID.to_string()
        } else {
            validate_gemini_model_id(trimmed).map_err(StorageError::InvalidInput)?
        };
        self.set_setting("global_model_id", Some(&resolved_id))?;
        self.set_setting("global_thinking_level", Some(thinking_level.as_str()))?;
        self.load_model_settings()
    }

    pub fn save_coach_model_override(
        &self,
        model_id: Option<&str>,
        thinking_level: Option<ThinkingLevel>,
    ) -> Result<ModelSettings, StorageError> {
        let cleaned_id = match model_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => Some(validate_gemini_model_id(raw).map_err(StorageError::InvalidInput)?),
            None => None,
        };
        self.set_setting("coach_model_override_id", cleaned_id.as_deref())?;
        self.set_setting(
            "coach_thinking_override",
            thinking_level.map(|t| t.as_str()),
        )?;
        self.load_model_settings()
    }

    pub fn update_activity_metadata(
        &self,
        garmin_id: i64,
        name: Option<&str>,
        garmin_notes: Option<&str>,
    ) -> Result<bool, StorageError> {
        let cleaned_name = name.map(str::trim).filter(|s| !s.is_empty());
        let cleaned_notes = garmin_notes.map(str::trim).filter(|s| !s.is_empty());
        let conn = self.conn.lock().unwrap();
        let changed = match cleaned_name {
            Some(n) => conn.execute(
                "UPDATE activities SET name = ?1, garmin_notes = ?2 WHERE garmin_id = ?3",
                params![n, cleaned_notes, garmin_id],
            )?,
            None => conn.execute(
                "UPDATE activities SET garmin_notes = ?1 WHERE garmin_id = ?2",
                params![cleaned_notes, garmin_id],
            )?,
        };
        Ok(changed > 0)
    }

    pub fn upsert_weight_entry(&self, entry: &WeightEntry) -> Result<(), StorageError> {
        self.conn.lock().unwrap().execute(
            "INSERT INTO weight_entries (
                timestamp_epoch_sec, timestamp_iso, weight_kg, body_fat_pct, body_water_pct, muscle_mass_kg, source
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            ON CONFLICT(timestamp_epoch_sec) DO UPDATE SET
                timestamp_iso = excluded.timestamp_iso,
                weight_kg = excluded.weight_kg,
                body_fat_pct = COALESCE(excluded.body_fat_pct, weight_entries.body_fat_pct),
                body_water_pct = COALESCE(excluded.body_water_pct, weight_entries.body_water_pct),
                muscle_mass_kg = COALESCE(excluded.muscle_mass_kg, weight_entries.muscle_mass_kg),
                source = excluded.source",
            params![
                entry.timestamp_epoch_sec,
                entry.timestamp_iso,
                entry.weight_kg,
                entry.body_fat_pct,
                entry.body_water_pct,
                entry.muscle_mass_kg,
                entry.source
            ],
        )?;
        Ok(())
    }

    pub fn list_weight_entries(&self, limit: usize) -> Result<Vec<WeightEntry>, StorageError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT timestamp_epoch_sec, timestamp_iso, weight_kg, body_fat_pct, body_water_pct, muscle_mass_kg, source
             FROM weight_entries ORDER BY timestamp_epoch_sec DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(WeightEntry {
                timestamp_epoch_sec: r.get(0)?,
                timestamp_iso: r.get(1)?,
                weight_kg: r.get(2)?,
                body_fat_pct: r.get(3)?,
                body_water_pct: r.get(4)?,
                muscle_mass_kg: r.get(5)?,
                source: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn upsert_activities_batch(&self, acts: &[ActivityRecord]) -> Result<(), StorageError> {
        if acts.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO activities (
                    garmin_id, name, type_key, start_iso, distance_m, duration_sec, moving_duration_sec,
                    elevation_gain_m, average_hr, max_hr, cadence_spm, training_load, shoe_name, is_hyrox, post_run_context_json, fit_temp_source, garmin_notes, is_pr, start_latitude, start_longitude, average_power_w, gear_uuid
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)
                ON CONFLICT(garmin_id) DO UPDATE SET
                    name=excluded.name, type_key=excluded.type_key, start_iso=excluded.start_iso,
                    distance_m=excluded.distance_m, duration_sec=excluded.duration_sec,
                    moving_duration_sec=excluded.moving_duration_sec, elevation_gain_m=excluded.elevation_gain_m,
                    average_hr=excluded.average_hr, max_hr=excluded.max_hr, cadence_spm=excluded.cadence_spm,
                    training_load=excluded.training_load,
                    shoe_name=COALESCE(excluded.shoe_name, activities.shoe_name),
                    is_hyrox=COALESCE(excluded.is_hyrox, activities.is_hyrox),
                    post_run_context_json=COALESCE(excluded.post_run_context_json, activities.post_run_context_json),
                    fit_temp_source=COALESCE(excluded.fit_temp_source, activities.fit_temp_source),
                    garmin_notes=COALESCE(excluded.garmin_notes, activities.garmin_notes),
                    is_pr=COALESCE(excluded.is_pr, activities.is_pr),
                    start_latitude=COALESCE(excluded.start_latitude, activities.start_latitude),
                    start_longitude=COALESCE(excluded.start_longitude, activities.start_longitude),
                    average_power_w=COALESCE(excluded.average_power_w, activities.average_power_w),
                    gear_uuid=COALESCE(excluded.gear_uuid, activities.gear_uuid)",
            )?;
            for act in acts {
                let hyrox_int = act.is_hyrox.map(|b| if b { 1i64 } else { 0i64 });
                let is_pr_int = act.is_pr.map(|b| if b { 1i64 } else { 0i64 });
                let post_run_json = act
                    .post_run_context
                    .as_ref()
                    .and_then(|c| serde_json::to_string(c).ok());
                let cleaned_notes = act.normalized_notes();
                stmt.execute(params![
                    act.garmin_id,
                    act.name,
                    act.type_key,
                    act.start_iso,
                    act.distance_m,
                    act.duration_sec,
                    act.moving_duration_sec,
                    act.elevation_gain_m,
                    act.average_hr,
                    act.max_hr,
                    act.cadence_spm,
                    act.training_load,
                    act.shoe_name,
                    hyrox_int,
                    post_run_json,
                    act.fit_temp_source,
                    cleaned_notes,
                    is_pr_int,
                    act.start_latitude,
                    act.start_longitude,
                    act.average_power_w,
                    act.gear_uuid
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_activity(&self, act: &ActivityRecord) -> Result<(), StorageError> {
        let hyrox_int = act.is_hyrox.map(|b| if b { 1i64 } else { 0i64 });
        let is_pr_int = act.is_pr.map(|b| if b { 1i64 } else { 0i64 });
        let post_run_json = act
            .post_run_context
            .as_ref()
            .and_then(|c| serde_json::to_string(c).ok());
        let cleaned_notes = act.normalized_notes();
        self.conn.lock().unwrap().execute(
            "INSERT INTO activities (
                garmin_id, name, type_key, start_iso, distance_m, duration_sec, moving_duration_sec,
                elevation_gain_m, average_hr, max_hr, cadence_spm, training_load, shoe_name, is_hyrox, post_run_context_json, fit_temp_source, garmin_notes, is_pr, start_latitude, start_longitude, average_power_w, gear_uuid
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)
            ON CONFLICT(garmin_id) DO UPDATE SET
                name=excluded.name, type_key=excluded.type_key, start_iso=excluded.start_iso,
                distance_m=excluded.distance_m, duration_sec=excluded.duration_sec,
                moving_duration_sec=excluded.moving_duration_sec, elevation_gain_m=excluded.elevation_gain_m,
                average_hr=excluded.average_hr, max_hr=excluded.max_hr, cadence_spm=excluded.cadence_spm,
                training_load=excluded.training_load,
                shoe_name=COALESCE(excluded.shoe_name, activities.shoe_name),
                is_hyrox=COALESCE(excluded.is_hyrox, activities.is_hyrox),
                post_run_context_json=COALESCE(excluded.post_run_context_json, activities.post_run_context_json),
                fit_temp_source=COALESCE(excluded.fit_temp_source, activities.fit_temp_source),
                garmin_notes=COALESCE(excluded.garmin_notes, activities.garmin_notes),
                is_pr=COALESCE(excluded.is_pr, activities.is_pr),
                start_latitude=COALESCE(excluded.start_latitude, activities.start_latitude),
                start_longitude=COALESCE(excluded.start_longitude, activities.start_longitude),
                average_power_w=COALESCE(excluded.average_power_w, activities.average_power_w),
                gear_uuid=COALESCE(excluded.gear_uuid, activities.gear_uuid)",
            params![
                act.garmin_id, act.name, act.type_key, act.start_iso, act.distance_m,
                act.duration_sec, act.moving_duration_sec, act.elevation_gain_m,
                act.average_hr, act.max_hr, act.cadence_spm, act.training_load, act.shoe_name,
                hyrox_int, post_run_json, act.fit_temp_source, cleaned_notes, is_pr_int,
                act.start_latitude, act.start_longitude, act.average_power_w, act.gear_uuid
            ],
        )?;
        Ok(())
    }

    pub fn set_activity_gear(
        &self,
        garmin_id: i64,
        gear_uuid: Option<&str>,
        shoe_name: Option<&str>,
    ) -> Result<bool, StorageError> {
        let cleaned_uuid = gear_uuid.map(str::trim).filter(|s| !s.is_empty());
        let cleaned_shoe = shoe_name.map(str::trim).filter(|s| !s.is_empty());
        if cleaned_uuid.is_none() && cleaned_shoe.is_none() {
            return Ok(false);
        }
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE activities
             SET gear_uuid = COALESCE(?1, gear_uuid),
                 shoe_name = COALESCE(?2, shoe_name)
             WHERE garmin_id = ?3",
            params![cleaned_uuid, cleaned_shoe, garmin_id],
        )?;
        Ok(changed > 0)
    }

    pub fn list_activities(&self, limit: usize) -> Result<Vec<ActivityRecord>, StorageError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT garmin_id, name, type_key, start_iso, distance_m, duration_sec, moving_duration_sec,
                    elevation_gain_m, average_hr, max_hr, cadence_spm, training_load, shoe_name, is_hyrox, post_run_context_json, fit_temp_source, garmin_notes, is_pr, start_latitude, start_longitude, average_power_w, gear_uuid
             FROM activities ORDER BY start_iso DESC, garmin_id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], map_activity_row)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn list_activities_page(
        &self,
        limit: usize,
        offset: usize,
        search: Option<&str>,
        sport: Option<&str>,
    ) -> Result<ActivitiesPage, StorageError> {
        let mut clauses: Vec<String> = Vec::new();
        let mut filter_params: Vec<Value> = Vec::new();

        if let Some(raw_q) = search.map(str::trim).filter(|s| !s.is_empty()) {
            let like = format!("%{}%", raw_q.to_lowercase());
            clauses.push(
                "(LOWER(COALESCE(name, '')) LIKE ? OR LOWER(COALESCE(type_key, '')) LIKE ? OR LOWER(COALESCE(garmin_notes, '')) LIKE ? OR LOWER(COALESCE(start_iso, '')) LIKE ?)".to_string(),
            );
            for _ in 0..4 {
                filter_params.push(Value::Text(like.clone()));
            }
        }

        if let Some(raw_sport) = sport.map(str::trim).filter(|s| !s.is_empty()) {
            let s = raw_sport.to_lowercase();
            match s.as_str() {
                "all" => {}
                "running" => {
                    clauses.push("LOWER(COALESCE(type_key, '')) LIKE '%run%'".to_string());
                }
                "swimming" => {
                    clauses.push("LOWER(COALESCE(type_key, '')) LIKE '%swim%'".to_string());
                }
                "cycling" => {
                    clauses.push(
                        "(LOWER(COALESCE(type_key, '')) LIKE '%cycl%' OR LOWER(COALESCE(type_key, '')) LIKE '%bik%' OR LOWER(COALESCE(type_key, '')) LIKE '%ride%')".to_string(),
                    );
                }
                "other" => {
                    clauses.push(
                        "NOT (LOWER(COALESCE(type_key, '')) LIKE '%run%' OR LOWER(COALESCE(type_key, '')) LIKE '%swim%' OR LOWER(COALESCE(type_key, '')) LIKE '%cycl%' OR LOWER(COALESCE(type_key, '')) LIKE '%bik%' OR LOWER(COALESCE(type_key, '')) LIKE '%ride%')".to_string(),
                    );
                }
                _ => {
                    clauses.push("LOWER(COALESCE(type_key, '')) LIKE ?".to_string());
                    filter_params.push(Value::Text(format!("%{s}%")));
                }
            }
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };

        let conn = self.conn.lock().unwrap();
        let count_sql = format!("SELECT COUNT(*) FROM activities {where_sql}");
        let total_i64: i64 =
            conn.query_row(&count_sql, params_from_iter(filter_params.iter()), |r| r.get(0))?;
        let total_count = usize::try_from(total_i64.max(0)).unwrap_or(0);

        let clamped_limit = limit.clamp(1, 200);
        let mut page_params = filter_params;
        page_params.push(Value::Integer(clamped_limit as i64));
        page_params.push(Value::Integer(offset as i64));

        let page_sql = format!(
            "SELECT garmin_id, name, type_key, start_iso, distance_m, duration_sec, moving_duration_sec,
                    elevation_gain_m, average_hr, max_hr, cadence_spm, training_load, shoe_name, is_hyrox, post_run_context_json, fit_temp_source, garmin_notes, is_pr, start_latitude, start_longitude, average_power_w, gear_uuid
             FROM activities {where_sql} ORDER BY start_iso DESC, garmin_id DESC LIMIT ? OFFSET ?"
        );
        let mut stmt = conn.prepare(&page_sql)?;
        let rows = stmt.query_map(params_from_iter(page_params.iter()), map_activity_row)?;
        let activities = rows.collect::<Result<Vec<_>, _>>()?;
        let has_more = offset.saturating_add(activities.len()) < total_count;

        Ok(ActivitiesPage {
            activities,
            total_count,
            has_more,
        })
    }

    pub fn upsert_day(&self, day: &DayRecord) -> Result<(), StorageError> {
        let sleep_sec = day.sleep_seconds.or(day.sleep_duration_sec);
        let bb_series_json = day
            .body_battery_series
            .as_ref()
            .filter(|v| !v.is_empty())
            .and_then(|v| serde_json::to_string(v).ok());
        self.conn.lock().unwrap().execute(
            "INSERT INTO days (
                date, resting_hr, stress_avg, body_battery_high, body_battery_latest,
                body_battery_low, body_battery_charged, body_battery_drained, body_battery_series_json,
                steps, step_goal, sleep_seconds, sleep_duration_sec, sleep_score,
                sleep_start, sleep_end, sleep_deep_sec, sleep_light_sec, sleep_rem_sec, sleep_awake_sec,
                hrv_last_night, hrv_status, hrv_weekly_avg, hrv_baseline_low, hrv_baseline_high,
                sleep_need_minutes, sleep_baseline_minutes, sleep_awake_count, sleep_avg_hr, sleep_stress,
                sleep_respiration_avg, sleep_respiration_low, sleep_respiration_high, sleep_quality,
                hrv_last_night_5min_high
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32, ?33, ?34, ?35)
            ON CONFLICT(date) DO UPDATE SET
                resting_hr=COALESCE(excluded.resting_hr, days.resting_hr),
                stress_avg=COALESCE(excluded.stress_avg, days.stress_avg),
                body_battery_high=COALESCE(excluded.body_battery_high, days.body_battery_high),
                body_battery_latest=COALESCE(excluded.body_battery_latest, days.body_battery_latest),
                body_battery_low=COALESCE(excluded.body_battery_low, days.body_battery_low),
                body_battery_charged=COALESCE(excluded.body_battery_charged, days.body_battery_charged),
                body_battery_drained=COALESCE(excluded.body_battery_drained, days.body_battery_drained),
                body_battery_series_json=COALESCE(excluded.body_battery_series_json, days.body_battery_series_json),
                steps=COALESCE(excluded.steps, days.steps),
                step_goal=COALESCE(excluded.step_goal, days.step_goal),
                sleep_seconds=COALESCE(excluded.sleep_seconds, days.sleep_seconds),
                sleep_duration_sec=COALESCE(excluded.sleep_duration_sec, days.sleep_duration_sec),
                sleep_score=COALESCE(excluded.sleep_score, days.sleep_score),
                sleep_start=COALESCE(excluded.sleep_start, days.sleep_start),
                sleep_end=COALESCE(excluded.sleep_end, days.sleep_end),
                sleep_deep_sec=COALESCE(excluded.sleep_deep_sec, days.sleep_deep_sec),
                sleep_light_sec=COALESCE(excluded.sleep_light_sec, days.sleep_light_sec),
                sleep_rem_sec=COALESCE(excluded.sleep_rem_sec, days.sleep_rem_sec),
                sleep_awake_sec=COALESCE(excluded.sleep_awake_sec, days.sleep_awake_sec),
                hrv_last_night=COALESCE(excluded.hrv_last_night, days.hrv_last_night),
                hrv_status=COALESCE(excluded.hrv_status, days.hrv_status),
                hrv_weekly_avg=COALESCE(excluded.hrv_weekly_avg, days.hrv_weekly_avg),
                hrv_baseline_low=COALESCE(excluded.hrv_baseline_low, days.hrv_baseline_low),
                hrv_baseline_high=COALESCE(excluded.hrv_baseline_high, days.hrv_baseline_high),
                sleep_need_minutes=COALESCE(excluded.sleep_need_minutes, days.sleep_need_minutes),
                sleep_baseline_minutes=COALESCE(excluded.sleep_baseline_minutes, days.sleep_baseline_minutes),
                sleep_awake_count=COALESCE(excluded.sleep_awake_count, days.sleep_awake_count),
                sleep_avg_hr=COALESCE(excluded.sleep_avg_hr, days.sleep_avg_hr),
                sleep_stress=COALESCE(excluded.sleep_stress, days.sleep_stress),
                sleep_respiration_avg=COALESCE(excluded.sleep_respiration_avg, days.sleep_respiration_avg),
                sleep_respiration_low=COALESCE(excluded.sleep_respiration_low, days.sleep_respiration_low),
                sleep_respiration_high=COALESCE(excluded.sleep_respiration_high, days.sleep_respiration_high),
                sleep_quality=COALESCE(excluded.sleep_quality, days.sleep_quality),
                hrv_last_night_5min_high=COALESCE(excluded.hrv_last_night_5min_high, days.hrv_last_night_5min_high)",
            params![
                day.date,
                day.resting_hr,
                day.stress_avg,
                day.body_battery_high,
                day.body_battery_latest,
                day.body_battery_low,
                day.body_battery_charged,
                day.body_battery_drained,
                bb_series_json,
                day.steps,
                day.step_goal,
                sleep_sec,
                sleep_sec,
                day.sleep_score,
                day.sleep_start,
                day.sleep_end,
                day.sleep_deep_sec,
                day.sleep_light_sec,
                day.sleep_rem_sec,
                day.sleep_awake_sec,
                day.hrv_last_night,
                day.hrv_status,
                day.hrv_weekly_avg,
                day.hrv_baseline_low,
                day.hrv_baseline_high,
                day.sleep_need_minutes,
                day.sleep_baseline_minutes,
                day.sleep_awake_count,
                day.sleep_avg_hr,
                day.sleep_stress,
                day.sleep_respiration_avg,
                day.sleep_respiration_low,
                day.sleep_respiration_high,
                day.sleep_quality,
                day.hrv_last_night_5min_high
            ],
        )?;
        Ok(())
    }

    pub fn list_days(&self, limit: usize) -> Result<Vec<DayRecord>, StorageError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT date, resting_hr, stress_avg, body_battery_high, body_battery_latest,
                    body_battery_low, body_battery_charged, body_battery_drained, body_battery_series_json,
                    steps, step_goal, sleep_seconds, sleep_duration_sec, sleep_score,
                    sleep_start, sleep_end, sleep_deep_sec, sleep_light_sec, sleep_rem_sec, sleep_awake_sec,
                    hrv_last_night, hrv_status, hrv_weekly_avg, hrv_baseline_low, hrv_baseline_high,
                    sleep_need_minutes, sleep_baseline_minutes, sleep_awake_count, sleep_avg_hr, sleep_stress,
                    sleep_respiration_avg, sleep_respiration_low, sleep_respiration_high, sleep_quality,
                    hrv_last_night_5min_high
             FROM days ORDER BY date DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            let bb_series_str: Option<String> = r.get(8)?;
            let s1: Option<i32> = r.get(11)?;
            let s2: Option<i32> = r.get(12)?;
            let sleep_sec = s1.or(s2);
            Ok(DayRecord {
                date: r.get(0)?,
                resting_hr: r.get(1)?,
                stress_avg: r.get(2)?,
                body_battery_high: r.get(3)?,
                body_battery_latest: r.get(4)?,
                body_battery_low: r.get(5)?,
                body_battery_charged: r.get(6)?,
                body_battery_drained: r.get(7)?,
                body_battery_series: bb_series_str
                    .and_then(|s| serde_json::from_str::<Vec<BodyBatteryPoint>>(&s).ok())
                    .filter(|v| !v.is_empty()),
                steps: r.get(9)?,
                step_goal: r.get(10)?,
                sleep_seconds: sleep_sec,
                sleep_duration_sec: sleep_sec,
                sleep_score: r.get(13)?,
                sleep_start: r.get(14)?,
                sleep_end: r.get(15)?,
                sleep_deep_sec: r.get(16)?,
                sleep_light_sec: r.get(17)?,
                sleep_rem_sec: r.get(18)?,
                sleep_awake_sec: r.get(19)?,
                hrv_last_night: r.get(20)?,
                hrv_status: r.get(21)?,
                hrv_weekly_avg: r.get(22)?,
                hrv_baseline_low: r.get(23)?,
                hrv_baseline_high: r.get(24)?,
                sleep_need_minutes: r.get(25)?,
                sleep_baseline_minutes: r.get(26)?,
                sleep_awake_count: r.get(27)?,
                sleep_avg_hr: r.get(28)?,
                sleep_stress: r.get(29)?,
                sleep_respiration_avg: r.get(30)?,
                sleep_respiration_low: r.get(31)?,
                sleep_respiration_high: r.get(32)?,
                sleep_quality: r.get(33)?,
                hrv_last_night_5min_high: r.get(34)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn get_daily_briefing(&self, date: &str) -> Result<Option<DailyBriefingRecord>, StorageError> {
        self.get_scoped_briefing("", date)
    }

    pub fn upsert_daily_briefing(&self, briefing: &DailyBriefingRecord) -> Result<(), StorageError> {
        self.upsert_scoped_briefing("", briefing)
    }

    pub fn get_scoped_briefing(
        &self,
        scope: &str,
        date: &str,
    ) -> Result<Option<DailyBriefingRecord>, StorageError> {
        let key = if scope.is_empty() {
            date.to_string()
        } else {
            format!("{scope}:{date}")
        };
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT date, headline, body, action_cue, model_id, thinking_level, had_sleep, generated_at, updated_at
             FROM briefings WHERE date = ?1 LIMIT 1",
        )?;
        let mut rows = stmt.query_map(params![key], |r| {
            let had_sleep_int: i64 = r.get(6)?;
            let raw_updated_at: Option<String> = r.get(8)?;
            let updated_at = raw_updated_at
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            Ok(DailyBriefingRecord {
                date: date.to_string(),
                headline: r.get(1)?,
                body: r.get(2)?,
                action_cue: r.get(3)?,
                model_id: r.get(4)?,
                thinking_level: r.get(5)?,
                had_sleep: had_sleep_int != 0,
                generated_at: r.get(7)?,
                updated_at,
            })
        })?;
        match rows.next() {
            Some(row) => Ok(Some(row?)),
            None => Ok(None),
        }
    }

    pub fn upsert_scoped_briefing(
        &self,
        scope: &str,
        briefing: &DailyBriefingRecord,
    ) -> Result<(), StorageError> {
        let key = if scope.is_empty() {
            briefing.date.clone()
        } else {
            format!("{scope}:{}", briefing.date)
        };
        let updated_at = briefing
            .updated_at
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
        self.conn.lock().unwrap().execute(
            "INSERT INTO briefings (
                date, headline, body, action_cue, model_id, thinking_level, had_sleep, generated_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(date) DO UPDATE SET
                headline = excluded.headline,
                body = excluded.body,
                action_cue = excluded.action_cue,
                model_id = excluded.model_id,
                thinking_level = excluded.thinking_level,
                had_sleep = excluded.had_sleep,
                generated_at = excluded.generated_at,
                updated_at = excluded.updated_at",
            params![
                key,
                briefing.headline,
                briefing.body,
                briefing.action_cue,
                briefing.model_id,
                briefing.thinking_level,
                if briefing.had_sleep { 1i64 } else { 0i64 },
                briefing.generated_at,
                updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_theme_mode(&self) -> Result<String, StorageError> {
        match self.get_setting("theme_mode")?.as_deref() {
            Some("dark") => Ok("dark".to_string()),
            Some("light") => Ok("light".to_string()),
            _ => Ok("system".to_string()),
        }
    }

    pub fn set_theme_mode(&self, mode: &str) -> Result<String, StorageError> {
        let normalized = match mode.trim().to_ascii_lowercase().as_str() {
            "dark" => "dark",
            "light" => "light",
            _ => "system",
        };
        self.set_setting("theme_mode", Some(normalized))?;
        Ok(normalized.to_string())
    }

    pub fn get_activity(&self, garmin_id: i64) -> Result<Option<ActivityRecord>, StorageError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT garmin_id, name, type_key, start_iso, distance_m, duration_sec, moving_duration_sec,
                    elevation_gain_m, average_hr, max_hr, cadence_spm, training_load, shoe_name, is_hyrox, post_run_context_json, fit_temp_source, garmin_notes, is_pr, start_latitude, start_longitude, average_power_w, gear_uuid
             FROM activities WHERE garmin_id = ?1 LIMIT 1",
        )?;
        let mut rows = stmt.query_map(params![garmin_id], map_activity_row)?;
        match rows.next() {
            Some(row) => Ok(Some(row?)),
            None => Ok(None),
        }
    }

    pub fn is_lifetime_backfill_completed(&self) -> Result<bool, StorageError> {
        Ok(self
            .get_setting("lifetime_backfill_completed")?
            .as_deref()
            == Some("true"))
    }

    pub fn set_lifetime_backfill_completed(&self, completed: bool) -> Result<(), StorageError> {
        self.set_setting(
            "lifetime_backfill_completed",
            if completed { Some("true") } else { None },
        )
    }

    pub fn count_activities(&self) -> Result<usize, StorageError> {
        let conn = self.conn.lock().unwrap();
        let cnt: i64 = conn.query_row("SELECT COUNT(*) FROM activities", [], |r| r.get(0))?;
        Ok(cnt.max(0) as usize)
    }

    pub fn upsert_fit_track(&self, garmin_id: i64, track: &FitTrackAnalysis) -> Result<(), StorageError> {
        let json = serde_json::to_string(track)?;
        let updated_at = chrono::Utc::now().to_rfc3339();
        self.conn.lock().unwrap().execute(
            "INSERT INTO fit_tracks (garmin_id, track_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(garmin_id) DO UPDATE SET
                track_json = excluded.track_json,
                updated_at = excluded.updated_at",
            params![garmin_id, json, updated_at],
        )?;
        Ok(())
    }

    pub fn get_fit_track(&self, garmin_id: i64) -> Result<Option<FitTrackAnalysis>, StorageError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT track_json FROM fit_tracks WHERE garmin_id = ?1 LIMIT 1")?;
        let mut rows = stmt.query_map(params![garmin_id], |r| r.get::<_, String>(0))?;
        match rows.next() {
            Some(raw) => {
                let text = raw?;
                let parsed: FitTrackAnalysis = serde_json::from_str(&text)?;
                Ok(Some(parsed))
            }
            None => Ok(None),
        }
    }

    pub fn list_cached_fit_track_ids(&self) -> Result<HashSet<i64>, StorageError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT garmin_id FROM fit_tracks")?;
        let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
        Ok(rows.filter_map(Result::ok).collect())
    }

    pub fn list_all_fit_tracks(&self) -> Result<Vec<(i64, FitTrackAnalysis)>, StorageError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT garmin_id, track_json FROM fit_tracks")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            if let Ok((id, raw)) = row {
                if let Ok(parsed) = serde_json::from_str::<FitTrackAnalysis>(&raw) {
                    out.push((id, parsed));
                }
            }
        }
        Ok(out)
    }

    pub fn load_fit_efficiency_cache(
        &self,
    ) -> Result<HashMap<i64, crate::trends::CachedFitEfficiencyMeta>, StorageError> {
        #[derive(Deserialize)]
        struct MinimalPointPower {
            #[serde(default)]
            power_w: Option<f64>,
        }
        #[derive(Deserialize)]
        struct MinimalLapPower {
            #[serde(default)]
            avg_power_w: Option<f64>,
            #[serde(default)]
            moving_sec: f64,
            #[serde(default)]
            elapsed_sec: f64,
        }
        #[derive(Deserialize)]
        struct MinimalFitForEfficiency {
            #[serde(default)]
            swim_summary: Option<SwimSummary>,
            #[serde(default)]
            swim_lengths: Vec<SwimLength>,
            #[serde(default)]
            laps: Vec<MinimalLapPower>,
            #[serde(default)]
            full_points: Vec<MinimalPointPower>,
        }

        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT garmin_id, track_json FROM fit_tracks")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;

        let mut out = HashMap::new();
        for row in rows {
            let Ok((garmin_id, raw_json)) = row else {
                continue;
            };
            let Ok(parsed) = serde_json::from_str::<MinimalFitForEfficiency>(&raw_json) else {
                continue;
            };

            let non_outlier_paces: Vec<f64> = parsed
                .swim_lengths
                .iter()
                .filter(|l| l.is_active && !l.is_outlier)
                .filter_map(|l| l.pace_sec_per_100m)
                .filter(|p| *p > 0.0 && p.is_finite())
                .collect();
            let non_outlier_swolfs: Vec<f64> = parsed
                .swim_lengths
                .iter()
                .filter(|l| l.is_active && !l.is_outlier)
                .filter_map(|l| l.swolf)
                .filter(|s| *s > 0.0 && s.is_finite())
                .collect();

            let median_active_pace_sec_per_100m = crate::trends::median_f64(&non_outlier_paces)
                .or_else(|| {
                    parsed
                        .swim_summary
                        .as_ref()
                        .and_then(|s| s.median_pace_sec_per_100m)
                });
            let median_swolf = crate::trends::median_f64(&non_outlier_swolfs).or_else(|| {
                parsed
                    .swim_summary
                    .as_ref()
                    .and_then(|s| s.median_swolf.or(s.avg_swolf))
            });

            // Fallback average power from laps (duration-weighted) or 1Hz points
            let mut lap_pwr_sum = 0.0;
            let mut lap_sec_sum = 0.0;
            for lap in &parsed.laps {
                if let Some(pw) = lap.avg_power_w.filter(|p| *p > 0.0 && p.is_finite()) {
                    let dur = if lap.moving_sec > 0.0 {
                        lap.moving_sec
                    } else if lap.elapsed_sec > 0.0 {
                        lap.elapsed_sec
                    } else {
                        1.0
                    };
                    lap_pwr_sum += pw * dur;
                    lap_sec_sum += dur;
                }
            }
            let avg_power_w = if lap_sec_sum > 0.0 {
                Some(lap_pwr_sum / lap_sec_sum)
            } else {
                let pts: Vec<f64> = parsed
                    .full_points
                    .iter()
                    .filter_map(|p| p.power_w)
                    .filter(|p| *p > 0.0 && p.is_finite())
                    .collect();
                if pts.is_empty() {
                    None
                } else {
                    Some(pts.iter().sum::<f64>() / pts.len() as f64)
                }
            };

            if median_active_pace_sec_per_100m.is_some()
                || median_swolf.is_some()
                || avg_power_w.is_some()
            {
                out.insert(
                    garmin_id,
                    crate::trends::CachedFitEfficiencyMeta {
                        median_active_pace_sec_per_100m,
                        median_swolf,
                        avg_power_w,
                    },
                );
            }
        }
        Ok(out)
    }

    pub fn compute_personal_records(&self) -> Result<RecordsPayload, StorageError> {
        self.compute_personal_records_with_progress(|_, _, _| {})
    }

    pub fn compute_personal_records_with_progress<F>(
        &self,
        mut on_progress: F,
    ) -> Result<RecordsPayload, StorageError>
    where
        F: FnMut(usize, usize, &str),
    {
        #[derive(serde::Deserialize)]
        struct MinimalFitForRecords {
            #[serde(default)]
            full_points: Vec<FitTrackPoint>,
            #[serde(default)]
            laps: Vec<FitLap>,
            #[serde(default)]
            hyrox_dissection: Option<HyroxDissection>,
        }

        let activities = self.list_activities(20_000)?;
        let fit_track_ids = self.list_cached_fit_track_ids()?;

        let outdoor_candidates_total = activities
            .iter()
            .filter(|a| is_outdoor_run(a) && a.distance_m >= 1_000.0 && a.is_hyrox != Some(true))
            .count();
        on_progress(
            0,
            outdoor_candidates_total,
            "Scanning synced activities & cached FIT tracks…",
        );

        const STANDARD_DISTANCES: [(&str, f64); 5] = [
            ("1K", 1_000.0),
            ("5K", 5_000.0),
            ("10K", 10_000.0),
            ("Half Marathon", 21_097.5),
            ("Marathon", 42_195.0),
        ];

        let mut efforts: Vec<DistanceRecordEntry> = Vec::new();
        let mut hyrox_sessions: Vec<(&ActivityRecord, Option<HyroxDissection>)> = Vec::new();
        let mut total_outdoor_runs = 0usize;
        let mut scanned_fit_runs = 0usize;

        for a in &activities {
            let cached_fit: Option<MinimalFitForRecords> = if fit_track_ids.contains(&a.garmin_id) {
                let raw_json: Option<String> = {
                    let conn = self.conn.lock().unwrap();
                    let mut stmt =
                        conn.prepare_cached("SELECT track_json FROM fit_tracks WHERE garmin_id = ?1 LIMIT 1")?;
                    let mut rows = stmt.query_map(params![a.garmin_id], |r| r.get::<_, String>(0))?;
                    rows.next().and_then(Result::ok)
                };
                raw_json.and_then(|txt| serde_json::from_str::<MinimalFitForRecords>(&txt).ok())
            } else {
                None
            };

            let resolved_dissection = if let Some(ref fit) = cached_fit {
                if !fit.laps.is_empty() {
                    crate::garmin::dissect_hyrox_laps(&fit.laps, a.is_hyrox == Some(true))
                } else if a.is_hyrox == Some(true) {
                    fit.hyrox_dissection.clone()
                } else {
                    None
                }
            } else {
                None
            };
            let is_hyrox_session = a.is_hyrox == Some(true)
                || resolved_dissection.as_ref().map_or(false, |d| d.is_hyrox_sim);

            if is_hyrox_session {
                hyrox_sessions.push((a, resolved_dissection));
                continue;
            }

            if !is_outdoor_run(a) || a.distance_m < 1_000.0 {
                continue;
            }
            total_outdoor_runs += 1;
            let date_str = a.start_iso.get(..10).unwrap_or(&a.start_iso).to_string();
            let display_name = if a.name.trim().is_empty() {
                a.type_key.clone()
            } else {
                a.name.clone()
            };

            // Use active/timer time for best-stretch / PR windows so paused workouts match Garmin Connect.
            let active_sec = if a.moving_duration_sec > 0.0 {
                a.moving_duration_sec
            } else {
                a.duration_sec
            };
            let activity_avg_speed_mps = if active_sec > 0.0 && a.distance_m > 0.0 {
                Some(a.distance_m / active_sec)
            } else {
                None
            };

            let fit_points_opt: Option<Vec<FitTrackPoint>> = cached_fit
                .map(|m| m.full_points)
                .filter(|p| {
                    p.len() >= 10
                        && p.iter()
                            .filter(|pt| has_valid_gps_coord(pt.latitude_deg, pt.longitude_deg))
                            .count()
                            >= 10
                });

            if let Some(points) = fit_points_opt {
                scanned_fit_runs += 1;
                let track_span = points
                    .last()
                    .zip(points.first())
                    .map(|(last, first)| last.distance_m - first.distance_m)
                    .unwrap_or(0.0);
                let whole_run_plausible = !activity_avg_speed_mps
                    .map_or(false, |spd| spd >= max_plausible_speed_mps(a.distance_m));
                if whole_run_plausible {
                    for &(label, target_m) in &STANDARD_DISTANCES {
                        if track_span >= target_m {
                            if let Some((best_sec, seg_hr)) = fastest_stretch_in_points(
                                &points,
                                target_m,
                                activity_avg_speed_mps,
                                a.cadence_spm,
                                a.average_hr,
                            ) {
                                let effective_hr = seg_hr.or(a.average_hr);
                                if plausible_run_effort(target_m, best_sec, effective_hr) {
                                    efforts.push(DistanceRecordEntry {
                                        label: label.to_string(),
                                        distance_m: target_m,
                                        time_sec: best_sec,
                                        pace_sec_per_km: best_sec / (target_m / 1000.0),
                                        date: date_str.clone(),
                                        activity_id: a.garmin_id,
                                        activity_name: display_name.clone(),
                                        average_hr: effective_hr,
                                        source: "fit_best_stretch".to_string(),
                                    });
                                }
                            }
                        }
                    }
                }
            }

            if total_outdoor_runs % 25 == 0 {
                on_progress(
                    total_outdoor_runs,
                    outdoor_candidates_total,
                    &format!(
                        "Scanning activities & candidate FIT tracks ({total_outdoor_runs} / {outdoor_candidates_total})…"
                    ),
                );
            }
        }

        on_progress(
            outdoor_candidates_total,
            outdoor_candidates_total,
            "Finalizing personal records & milestones…",
        );

        let mut distance_records = Vec::new();
        for &(label, _) in &STANDARD_DISTANCES {
            if let Some(best) = efforts
                .iter()
                .filter(|e| e.label == label)
                .min_by(|a, b| a.time_sec.total_cmp(&b.time_sec))
            {
                distance_records.push(best.clone());
            }
        }

        // Yearly bests matrix
        let mut by_year: HashMap<i32, HashMap<String, DistanceRecordEntry>> = HashMap::new();
        for e in &efforts {
            if let Some(year) = e.date.get(..4).and_then(|y| y.parse::<i32>().ok()) {
                let year_map = by_year.entry(year).or_default();
                let replace = match year_map.get(&e.label) {
                    Some(cur) => e.time_sec < cur.time_sec,
                    None => true,
                };
                if replace {
                    year_map.insert(e.label.clone(), e.clone());
                }
            }
        }
        let mut yearly_bests: Vec<YearlyDistanceBest> = by_year
            .into_iter()
            .map(|(year, bests)| YearlyDistanceBest { year, bests })
            .collect();
        yearly_bests.sort_by(|a, b| b.year.cmp(&a.year));

        // Chronological progression series per standard distance ("How your record came down"),
        // matching macOS RecordsView.swift (trimming the slowest 5% outliers while keeping record breaks).
        let mut progression = Vec::with_capacity(STANDARD_DISTANCES.len());
        for &(label, dist_m) in &STANDARD_DISTANCES {
            let mut list: Vec<&DistanceRecordEntry> =
                efforts.iter().filter(|e| e.label == label).collect();
            list.sort_by(|a, b| a.date.cmp(&b.date).then_with(|| a.activity_id.cmp(&b.activity_id)));
            let total_runs = list.len();
            let mut record_breaks = 0usize;
            let mut best_so_far = f64::INFINITY;
            let mut raw_points = Vec::with_capacity(total_runs);
            for e in &list {
                let is_break = e.time_sec < best_so_far;
                if is_break {
                    best_so_far = e.time_sec;
                    record_breaks += 1;
                }
                raw_points.push(ProgressionPoint {
                    date: e.date.clone(),
                    time_sec: e.time_sec,
                    pace_sec_per_km: e.pace_sec_per_km,
                    activity_id: e.activity_id,
                    activity_name: e.activity_name.clone(),
                    is_record_break: is_break,
                });
            }
            let points = if raw_points.is_empty() {
                Vec::new()
            } else {
                let mut sorted_times: Vec<f64> = raw_points.iter().map(|p| p.time_sec).collect();
                sorted_times.sort_by(|a, b| a.total_cmp(b));
                let p95_idx = ((sorted_times.len() * 95) / 100).min(sorted_times.len() - 1);
                let slowest = sorted_times[p95_idx];
                raw_points
                    .into_iter()
                    .filter(|p| p.time_sec <= slowest || p.is_record_break)
                    .collect()
            };
            progression.push(DistanceProgressionSeries {
                label: label.to_string(),
                distance_m: dist_m,
                total_runs,
                broken_count: record_breaks.saturating_sub(1),
                points,
            });
        }

        // Riegel race predictions from efforts >= 5K in last 4 months (fallback 12 months)
        let today = Local::now().date_naive();
        let cutoff_4m = (today - Duration::days(122)).format("%Y-%m-%d").to_string();
        let cutoff_12m = (today - Duration::days(365)).format("%Y-%m-%d").to_string();
        let mut pred_window_months = 4;
        let mut pred_sources: Vec<&DistanceRecordEntry> = efforts
            .iter()
            .filter(|e| e.distance_m >= 5_000.0 && e.date >= cutoff_4m)
            .collect();
        if pred_sources.is_empty() {
            pred_window_months = 12;
            pred_sources = efforts
                .iter()
                .filter(|e| e.distance_m >= 5_000.0 && e.date >= cutoff_12m)
                .collect();
        }
        let mut predictions = Vec::new();
        const PRED_TARGETS: [(&str, f64); 4] = [
            ("5K", 5_000.0),
            ("10K", 10_000.0),
            ("Half Marathon", 21_097.5),
            ("Marathon", 42_195.0),
        ];
        for &(t_label, t_dist) in &PRED_TARGETS {
            let best_pred = pred_sources
                .iter()
                .filter(|s| s.distance_m >= t_dist / 4.0)
                .map(|s| {
                    let predicted = s.time_sec * (t_dist / s.distance_m).powf(1.06);
                    (*s, predicted)
                })
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((src, pred_sec)) = best_pred {
                predictions.push(RacePredictionEntry {
                    label: t_label.to_string(),
                    distance_m: t_dist,
                    predicted_sec: pred_sec,
                    pace_sec_per_km: pred_sec / (t_dist / 1000.0),
                    source_label: src.label.clone(),
                    source_time_sec: src.time_sec,
                    source_date: src.date.clone(),
                    source_activity_id: src.activity_id,
                });
            }
        }

        // Volume & elevation milestones
        let mut milestones = Vec::new();
        let runs: Vec<&ActivityRecord> = activities
            .iter()
            .filter(|a| a.type_key.to_lowercase().contains("run") && a.distance_m > 0.0)
            .collect();
        if let Some(longest) = runs.iter().max_by(|a, b| a.distance_m.total_cmp(&b.distance_m)) {
            let active = if longest.moving_duration_sec > 0.0 {
                longest.moving_duration_sec
            } else {
                longest.duration_sec
            };
            milestones.push(MilestoneRecordEntry {
                key: "longest_run".to_string(),
                label: "Longest Run".to_string(),
                value_display: format!("{:.2} km", longest.distance_m / 1000.0),
                value_num: longest.distance_m / 1000.0,
                date: longest.start_iso.get(..10).unwrap_or("").to_string(),
                activity_id: Some(longest.garmin_id),
                activity_name: Some(if longest.name.trim().is_empty() {
                    longest.type_key.clone()
                } else {
                    longest.name.clone()
                }),
                average_hr: longest.average_hr,
                pace_sec_per_km: if longest.distance_m > 0.0 && active > 0.0 {
                    Some(active / (longest.distance_m / 1000.0))
                } else {
                    None
                },
            });
        }

        if let Some(climb) = activities
            .iter()
            .filter(|a| !is_indoor_activity(&a.type_key) && a.elevation_gain_m > 0.0)
            .max_by(|a, b| a.elevation_gain_m.total_cmp(&b.elevation_gain_m))
        {
            milestones.push(MilestoneRecordEntry {
                key: "biggest_elevation".to_string(),
                label: "Biggest Elevation Gain".to_string(),
                value_display: format!("{} m", climb.elevation_gain_m.round() as i64),
                value_num: climb.elevation_gain_m,
                date: climb.start_iso.get(..10).unwrap_or("").to_string(),
                activity_id: Some(climb.garmin_id),
                activity_name: Some(if climb.name.trim().is_empty() {
                    climb.type_key.clone()
                } else {
                    climb.name.clone()
                }),
                average_hr: climb.average_hr,
                pace_sec_per_km: None,
            });
        }

        let mut weekly_run_km: HashMap<(i32, u32), (f64, NaiveDate)> = HashMap::new();
        for r in &runs {
            if let Some(d_str) = r.start_iso.get(..10) {
                if let Ok(nd) = NaiveDate::parse_from_str(d_str, "%Y-%m-%d") {
                    let iso = nd.iso_week();
                    let week_monday =
                        NaiveDate::from_isoywd_opt(iso.year(), iso.week(), chrono::Weekday::Mon)
                            .unwrap_or(nd);
                    let entry = weekly_run_km
                        .entry((iso.year(), iso.week()))
                        .or_insert((0.0, week_monday));
                    entry.0 += r.distance_m / 1000.0;
                }
            }
        }
        if let Some((_, (best_km, week_start))) = weekly_run_km
            .into_iter()
            .max_by(|a, b| a.1 .0.total_cmp(&b.1 .0))
        {
            milestones.push(MilestoneRecordEntry {
                key: "highest_weekly_km".to_string(),
                label: "Highest Weekly Running Volume".to_string(),
                value_display: format!("{best_km:.1} km"),
                value_num: best_km,
                date: week_start.format("%Y-%m-%d").to_string(),
                activity_id: None,
                activity_name: Some(format!("Week of {}", week_start.format("%Y-%m-%d"))),
                average_hr: None,
                pace_sec_per_km: None,
            });
        }

        if let Some(long_sess) = activities.iter().max_by(|a, b| {
            let da = if a.moving_duration_sec > 0.0 { a.moving_duration_sec } else { a.duration_sec };
            let db_sec = if b.moving_duration_sec > 0.0 { b.moving_duration_sec } else { b.duration_sec };
            da.total_cmp(&db_sec)
        }) {
            let sec = if long_sess.moving_duration_sec > 0.0 {
                long_sess.moving_duration_sec
            } else {
                long_sess.duration_sec
            };
            if sec > 0.0 {
                milestones.push(MilestoneRecordEntry {
                    key: "longest_session".to_string(),
                    label: "Longest Session".to_string(),
                    value_display: format_hms(sec),
                    value_num: sec,
                    date: long_sess.start_iso.get(..10).unwrap_or("").to_string(),
                    activity_id: Some(long_sess.garmin_id),
                    activity_name: Some(if long_sess.name.trim().is_empty() {
                        long_sess.type_key.clone()
                    } else {
                        long_sess.name.clone()
                    }),
                    average_hr: long_sess.average_hr,
                    pace_sec_per_km: None,
                });
            }
        }

        if let Some(hardest) = activities
            .iter()
            .filter(|a| a.training_load.unwrap_or(0.0) > 0.0)
            .max_by(|a, b| {
                a.training_load
                    .unwrap_or(0.0)
                    .total_cmp(&b.training_load.unwrap_or(0.0))
            })
        {
            if let Some(load) = hardest.training_load {
                milestones.push(MilestoneRecordEntry {
                    key: "hardest_effort".to_string(),
                    label: "Hardest Effort".to_string(),
                    value_display: format!("Load {}", load.round() as i64),
                    value_num: load,
                    date: hardest.start_iso.get(..10).unwrap_or("").to_string(),
                    activity_id: Some(hardest.garmin_id),
                    activity_name: Some(if hardest.name.trim().is_empty() {
                        hardest.type_key.clone()
                    } else {
                        hardest.name.clone()
                    }),
                    average_hr: hardest.average_hr,
                    pace_sec_per_km: None,
                });
            }
        }

        let hyrox_records = aggregate_hyrox_records(&hyrox_sessions);

        let pr_activities: Vec<ActivityRecord> = activities
            .into_iter()
            .filter(|a| a.is_pr == Some(true))
            .collect();

        Ok(RecordsPayload {
            distance_records,
            milestones,
            predictions,
            prediction_window_months: pred_window_months,
            yearly_bests,
            progression,
            pr_activities,
            total_outdoor_runs,
            scanned_fit_runs,
            hyrox_records,
            newly_downloaded_fits: 0,
            prefetch_warning: None,
        })
    }
}

fn aggregate_hyrox_records(sessions: &[(&ActivityRecord, Option<HyroxDissection>)]) -> HyroxRecordsSummary {
    if sessions.is_empty() {
        return HyroxRecordsSummary::default();
    }

    let mut fastest_full_sim: Option<HyroxRecordEntry> = None;
    let mut fastest_half_sim: Option<HyroxRecordEntry> = None;
    let mut best_clean_1k_run: Option<HyroxRecordEntry> = None;
    let mut best_compromised_resilience: Option<HyroxResilienceRecord> = None;
    let mut station_bests: [Option<HyroxStationRecord>; 8] = Default::default();

    for (a, dis_opt) in sessions {
        let total_sec = if a.duration_sec > 0.0 {
            a.duration_sec
        } else {
            a.moving_duration_sec
        };
        let date = a.start_iso.get(..10).unwrap_or(&a.start_iso).to_string();
        let name = if a.name.trim().is_empty() {
            a.type_key.clone()
        } else {
            a.name.clone()
        };
        let lower_name = name.to_lowercase();
        let has_half_marker = lower_name.contains("half")
            || lower_name.contains("4x4")
            || lower_name.contains("4×4");
        let has_full_marker = lower_name.contains("8x8")
            || lower_name.contains("8×8")
            || lower_name.contains("full")
            || lower_name.contains("race");

        let run_count = dis_opt.as_ref().map_or(0, |d| d.run_splits.len());
        let station_count = dis_opt.as_ref().map_or(0, |d| d.station_splits.len());

        let is_full_sim = if dis_opt.is_some() && (run_count > 0 || station_count > 0) {
            run_count >= 7 && station_count >= 7
        } else {
            a.is_hyrox == Some(true)
                && !has_half_marker
                && (has_full_marker || (a.distance_m >= 7_000.0 && total_sec >= 2_400.0))
        };

        let is_half_sim = if is_full_sim {
            false
        } else if dis_opt.is_some() && (run_count > 0 || station_count > 0) {
            run_count >= 4 && station_count >= 4
        } else {
            a.is_hyrox == Some(true) && has_half_marker && total_sec >= 600.0
        };

        if is_full_sim && total_sec > 0.0 {
            let candidate = HyroxRecordEntry {
                activity_id: a.garmin_id,
                activity_name: name.clone(),
                date: date.clone(),
                time_sec: total_sec,
                average_hr: a.average_hr,
                detail: Some(if dis_opt.is_some() && (run_count > 0 || station_count > 0) {
                    format!("{run_count} runs · {station_count} stations")
                } else {
                    "8×8 HYROX".to_string()
                }),
            };
            if fastest_full_sim
                .as_ref()
                .map_or(true, |cur| candidate.time_sec < cur.time_sec)
            {
                fastest_full_sim = Some(candidate);
            }
        }

        if is_half_sim && total_sec > 0.0 {
            let candidate = HyroxRecordEntry {
                activity_id: a.garmin_id,
                activity_name: name.clone(),
                date: date.clone(),
                time_sec: total_sec,
                average_hr: a.average_hr,
                detail: Some(if dis_opt.is_some() && (run_count > 0 || station_count > 0) {
                    format!("{run_count} runs · {station_count} stations")
                } else {
                    "4×4 Half-Sim".to_string()
                }),
            };
            if fastest_half_sim
                .as_ref()
                .map_or(true, |cur| candidate.time_sec < cur.time_sec)
            {
                fastest_half_sim = Some(candidate);
            }
        }

        if let Some(dis) = dis_opt {
            let best_split = dis
                .run_splits
                .iter()
                .filter_map(|s| {
                    if !(800.0..=1_300.0).contains(&s.distance_m) {
                        return None;
                    }
                    let sec = if s.moving_sec > 0.0 { s.moving_sec } else { s.elapsed_sec };
                    if sec <= 0.0 {
                        return None;
                    }
                    let pace = sec / (s.distance_m / 1000.0);
                    if (150.0..=600.0).contains(&pace) {
                        Some((pace, s.avg_hr_bpm))
                    } else {
                        None
                    }
                })
                .min_by(|x, y| x.0.total_cmp(&y.0));

            if let Some((pace_sec, split_hr)) = best_split {
                let candidate = HyroxRecordEntry {
                    activity_id: a.garmin_id,
                    activity_name: name.clone(),
                    date: date.clone(),
                    time_sec: pace_sec,
                    average_hr: split_hr.or(a.average_hr),
                    detail: Some("1 km HYROX run split".to_string()),
                };
                if best_clean_1k_run
                    .as_ref()
                    .map_or(true, |cur| candidate.time_sec < cur.time_sec)
                {
                    best_clean_1k_run = Some(candidate);
                }
            } else if let Some(clean_pace) = dis
                .clean_run_pace_sec_per_km
                .filter(|&p| (150.0..=600.0).contains(&p))
            {
                let candidate = HyroxRecordEntry {
                    activity_id: a.garmin_id,
                    activity_name: name.clone(),
                    date: date.clone(),
                    time_sec: clean_pace,
                    average_hr: a.average_hr,
                    detail: Some("Avg clean HYROX run".to_string()),
                };
                if best_clean_1k_run
                    .as_ref()
                    .map_or(true, |cur| candidate.time_sec < cur.time_sec)
                {
                    best_clean_1k_run = Some(candidate);
                }
            }

            if run_count >= 4 {
                if let Some(decay) = dis.compromised_pace_decay_sec.filter(|d| d.is_finite()) {
                    let candidate = HyroxResilienceRecord {
                        activity_id: a.garmin_id,
                        activity_name: name.clone(),
                        date: date.clone(),
                        decay_sec_per_km: decay,
                        run_count,
                        average_hr: a.average_hr,
                    };
                    if best_compromised_resilience
                        .as_ref()
                        .map_or(true, |cur| candidate.decay_sec_per_km < cur.decay_sec_per_km)
                    {
                        best_compromised_resilience = Some(candidate);
                    }
                }
            }

            if station_count >= 4 {
                for (idx, split) in dis
                    .station_splits
                    .iter()
                    .take(HYROX_STATION_NAMES.len())
                    .enumerate()
                {
                    let split_sec = if split.elapsed_sec > 0.0 {
                        split.elapsed_sec
                    } else {
                        split.moving_sec
                    };
                    if split_sec < 15.0 {
                        continue;
                    }
                    let candidate = HyroxStationRecord {
                        station_index: idx,
                        station_name: HYROX_STATION_NAMES[idx].to_string(),
                        activity_id: a.garmin_id,
                        activity_name: name.clone(),
                        date: date.clone(),
                        time_sec: split_sec,
                        average_hr: split.avg_hr_bpm,
                    };
                    if station_bests[idx]
                        .as_ref()
                        .map_or(true, |cur| candidate.time_sec < cur.time_sec)
                    {
                        station_bests[idx] = Some(candidate);
                    }
                }
            }
        }
    }

    HyroxRecordsSummary {
        total_hyrox_sessions: sessions.len(),
        fastest_full_sim,
        fastest_half_sim,
        best_clean_1k_run,
        best_compromised_resilience,
        best_station_splits: station_bests.into_iter().flatten().collect(),
    }
}

pub fn select_records_fit_prefetch_candidates(
    activities: &[ActivityRecord],
    cached_fit_ids: &HashSet<i64>,
    include_hyrox: bool,
    cap: usize,
) -> Vec<i64> {
    if cap == 0 {
        return Vec::new();
    }
    let mut selected = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();
    let mut push_id = |id: i64| {
        if selected.len() < cap && !cached_fit_ids.contains(&id) && seen.insert(id) {
            selected.push(id);
        }
    };

    // 1. All Garmin PR-flagged outdoor runs missing cached FIT tracks
    for a in activities {
        if a.is_pr == Some(true) && is_outdoor_run(a) && a.is_hyrox != Some(true) {
            push_id(a.garmin_id);
        }
    }

    // 2. All HYROX-tagged activities when HYROX/Hybrid is enabled
    if include_hyrox {
        for a in activities {
            if a.is_hyrox == Some(true) {
                push_id(a.garmin_id);
            }
        }
    }

    // 3. Top 5 fastest outdoor runs by average elapsed pace in each distance bucket
    const BUCKETS: [f64; 5] = [1_000.0, 5_000.0, 10_000.0, 21_097.5, 42_195.0];
    for bucket_m in BUCKETS {
        let mut ranked: Vec<(i64, f64)> = activities
            .iter()
            .filter_map(|a| {
                if !is_outdoor_run(a) || a.is_hyrox == Some(true) || a.distance_m < bucket_m {
                    return None;
                }
                let elapsed = if a.duration_sec > 0.0 {
                    a.duration_sec
                } else {
                    a.moving_duration_sec
                };
                if elapsed <= 0.0 || !plausible_run_effort(a.distance_m, elapsed, a.average_hr) {
                    return None;
                }
                let pace = elapsed / (a.distance_m / 1000.0);
                Some((a.garmin_id, pace))
            })
            .collect();
        ranked.sort_by(|x, y| x.1.total_cmp(&y.1));
        for (id, _) in ranked.into_iter().take(5) {
            push_id(id);
        }
    }

    selected
}

fn is_indoor_activity(type_key: &str) -> bool {
    let lower = type_key.to_lowercase();
    lower.contains("treadmill")
        || lower.contains("indoor")
        || lower.contains("virtual")
        || lower.contains("trainer")
}

fn is_outdoor_run(a: &ActivityRecord) -> bool {
    let lower = a.type_key.to_lowercase();
    lower.contains("run") && !is_indoor_activity(&lower)
}

/// Per-distance human plausibility speed ceiling (m/s), matching and tightening
/// `splits-mac/Splits/Store/Records.swift` (`distance / seconds < 6.7` for 1 km,
/// with realistic endurance drop-off for 5 km through Marathon so GPS jumps or
/// bike/car commutes logged as runs never sweep distance PRs).
pub fn max_plausible_speed_mps(distance_m: f64) -> f64 {
    if distance_m <= 1_500.0 {
        6.70 // 2:29/km (exact splits-mac Records.plausible bound)
    } else if distance_m <= 7_500.0 {
        5.95 // 2:48/km (~14:00 5K)
    } else if distance_m <= 15_000.0 {
        5.80 // 2:52/km (~28:44 10K)
    } else if distance_m <= 30_000.0 {
        5.60 // 2:59/km (~1:02:47 Half)
    } else {
        5.40 // 3:05/km (~2:10:14 Marathon)
    }
}

/// Rejects GPS-corrupted or vehicular runs where blazing pace pairs with
/// resting/walking heart rate (e.g., 2:46/km at 76 bpm) or non-physiological HR.
pub fn hr_plausible_for_speed(speed_mps: f64, avg_hr: Option<f64>) -> bool {
    let Some(hr) = avg_hr.filter(|v| v.is_finite() && *v > 0.0) else {
        return true;
    };
    if !(40.0..=235.0).contains(&hr) {
        return false;
    }
    if speed_mps >= 5.0 && hr < 130.0 {
        return false;
    }
    if speed_mps >= 4.0 && hr < 105.0 {
        return false;
    }
    if speed_mps >= 3.33 && hr < 85.0 {
        return false;
    }
    true
}

pub fn has_valid_gps_coord(lat: Option<f64>, lon: Option<f64>) -> bool {
    let (Some(la), Some(lo)) = (lat, lon) else {
        return false;
    };
    if !la.is_finite()
        || !lo.is_finite()
        || !(-90.0..=90.0).contains(&la)
        || !(-180.0..=180.0).contains(&lo)
    {
        return false;
    }
    la.abs() > 1e-6 || lo.abs() > 1e-6
}

pub fn gps_glitch_step_meters(dd: f64, dt: f64) -> f64 {
    if !dd.is_finite() || !dt.is_finite() {
        return 0.0;
    }
    if dd < -5.0 {
        return dd.abs();
    }
    if dd <= 0.0 {
        return 0.0;
    }
    if dt > 15.0 {
        return if dd > 25.0 { dd } else { 0.0 };
    }
    if dt <= 0.0 {
        return if dd > 10.5 { dd } else { 0.0 };
    }
    if (dd / dt) > 10.5 {
        dd
    } else {
        0.0
    }
}

pub fn max_glitch_meters_for_distance(distance_m: f64) -> f64 {
    if distance_m <= 1_500.0 {
        25.0
    } else if distance_m <= 7_500.0 {
        75.0
    } else if distance_m <= 15_000.0 {
        150.0
    } else if distance_m <= 30_000.0 {
        300.0
    } else {
        500.0
    }
}

pub fn is_gps_glitch_step(dd: f64, dt: f64) -> bool {
    gps_glitch_step_meters(dd, dt) > 0.0
}

pub fn normalize_cadence_spm(raw: Option<f64>) -> Option<f64> {
    let c = raw.filter(|v| v.is_finite() && *v > 0.0)?;
    Some(if c < 120.0 { c * 2.0 } else { c })
}

pub fn is_sparse_1k_speed_drift(
    target_m: f64,
    sec: f64,
    activity_avg_speed_mps: Option<f64>,
    median_sample_gap_sec: Option<f64>,
) -> bool {
    if target_m > 1_500.0 {
        return false;
    }
    if !sec.is_finite() || sec <= 0.0 {
        return true;
    }
    let Some(avg_spd) = activity_avg_speed_mps.filter(|v| v.is_finite() && *v > 0.0) else {
        return false;
    };
    let Some(gap) = median_sample_gap_sec.filter(|v| v.is_finite()) else {
        return false;
    };
    gap > 4.0 && (target_m / sec) > 1.55 * avg_spd
}

pub fn is_low_cadence_speed_spike(
    target_m: f64,
    sec: f64,
    activity_avg_speed_mps: Option<f64>,
    window_cadence_spm: Option<f64>,
    activity_cadence_spm: Option<f64>,
) -> bool {
    if target_m > 1_500.0 {
        return false;
    }
    if !sec.is_finite() || sec <= 0.0 {
        return true;
    }
    let Some(avg_spd) = activity_avg_speed_mps.filter(|v| v.is_finite() && *v > 0.0) else {
        return false;
    };
    let win_spd = target_m / sec;
    if win_spd <= 1.75 * avg_spd {
        return false;
    }
    let eff_cad = normalize_cadence_spm(window_cadence_spm)
        .or_else(|| normalize_cadence_spm(activity_cadence_spm));
    eff_cad.map_or(true, |c| c < 160.0)
}

pub fn plausible_run_effort(distance_m: f64, sec: f64, avg_hr: Option<f64>) -> bool {
    if !sec.is_finite() || !distance_m.is_finite() || sec <= 0.0 || distance_m <= 0.0 {
        return false;
    }
    let speed_mps = distance_m / sec;
    if speed_mps <= 0.5 || speed_mps >= max_plausible_speed_mps(distance_m) {
        return false;
    }
    hr_plausible_for_speed(speed_mps, avg_hr)
}

fn fastest_stretch_in_points(
    points: &[FitTrackPoint],
    target_m: f64,
    activity_avg_speed_mps: Option<f64>,
    activity_cadence_spm: Option<f64>,
    activity_avg_hr: Option<f64>,
) -> Option<(f64, Option<f64>)> {
    if points.len() < 2 || target_m <= 0.0 {
        return None;
    }
    let n = points.len();
    let mut active_time = vec![0.0_f64; n];
    let mut has_gps = vec![false; n];
    let mut glitch_prefix = vec![0.0_f64; n];
    let mut gps_count_prefix = vec![0usize; n + 1];
    let mut gps_dist_prefix = vec![0.0_f64; n];
    let mut sparse_gap_prefix = vec![0usize; n];
    let mut hr_sum = vec![0.0_f64; n + 1];
    let mut hr_cnt = vec![0usize; n + 1];
    let mut cad_sum = vec![0.0_f64; n + 1];
    let mut cad_cnt = vec![0usize; n + 1];

    for idx in 0..n {
        has_gps[idx] = has_valid_gps_coord(points[idx].latitude_deg, points[idx].longitude_deg);
        gps_count_prefix[idx + 1] = gps_count_prefix[idx] + usize::from(has_gps[idx]);
        if idx > 0 {
            let dd = points[idx].distance_m - points[idx - 1].distance_m;
            let dt_elapsed = points[idx].timestamp_sec - points[idx - 1].timestamp_sec;
            active_time[idx] = active_time[idx - 1]
                + if dt_elapsed > 0.0 && dt_elapsed <= 15.0 {
                    dt_elapsed
                } else {
                    0.0
                };
            glitch_prefix[idx] = glitch_prefix[idx - 1] + gps_glitch_step_meters(dd, dt_elapsed);
            let step_gps_dist = if has_gps[idx] && has_gps[idx - 1] && dd.is_finite() && dd > 0.0 {
                dd
            } else {
                0.0
            };
            gps_dist_prefix[idx] = gps_dist_prefix[idx - 1] + step_gps_dist;
            sparse_gap_prefix[idx] =
                sparse_gap_prefix[idx - 1] + usize::from(dt_elapsed > 4.0 && dt_elapsed <= 15.0);
        }
        let hr = points[idx].heart_rate_bpm.filter(|v| v.is_finite() && *v > 0.0);
        hr_sum[idx + 1] = hr_sum[idx] + hr.unwrap_or(0.0);
        hr_cnt[idx + 1] = hr_cnt[idx] + usize::from(hr.is_some());

        let cad = normalize_cadence_spm(points[idx].cadence_spm);
        cad_sum[idx + 1] = cad_sum[idx] + cad.unwrap_or(0.0);
        cad_cnt[idx + 1] = cad_cnt[idx] + usize::from(cad.is_some());
    }

    if gps_count_prefix[n] < 10 {
        return None;
    }

    let resolved_avg_speed = activity_avg_speed_mps.filter(|v| v.is_finite() && *v > 0.0).or_else(|| {
        let total_d = points.last()?.distance_m - points.first()?.distance_m;
        let total_active = active_time[n - 1] - active_time[0];
        let total_elapsed = points.last()?.timestamp_sec - points.first()?.timestamp_sec;
        let total_t = if total_active > 0.0 {
            total_active
        } else {
            total_elapsed
        };
        if total_d > 0.0 && total_t > 0.0 {
            Some(total_d / total_t)
        } else {
            None
        }
    });
    let resolved_act_cad = normalize_cadence_spm(activity_cadence_spm).or_else(|| {
        if cad_cnt[n] > 0 {
            Some(cad_sum[n] / cad_cnt[n] as f64)
        } else {
            None
        }
    });

    let glitch_budget = max_glitch_meters_for_distance(target_m);
    let mut best_sec: Option<f64> = None;
    let mut best_hr: Option<f64> = None;
    let mut j = 0usize;

    for i in 0..n {
        let start_d = points[i].distance_m;
        while j < n && (points[j].distance_m - start_d) < target_m {
            j += 1;
        }
        if j >= n {
            break;
        }
        if (glitch_prefix[j] - glitch_prefix[i]) > glitch_budget {
            continue;
        }
        if (gps_count_prefix[j + 1] - gps_count_prefix[i]) < 10 {
            continue;
        }
        if (gps_dist_prefix[j] - gps_dist_prefix[i]) < target_m * 0.85 {
            continue;
        }

        let end_d = points[j].distance_m - start_d;
        let dt = if j > i && end_d > target_m {
            let prev_d = points[j - 1].distance_m - start_d;
            let seg_d = points[j].distance_m - points[j - 1].distance_m;
            if seg_d > 0.0 && target_m >= prev_d {
                let frac = ((target_m - prev_d) / seg_d).clamp(0.0, 1.0);
                let interp_ts = active_time[j - 1] + frac * (active_time[j] - active_time[j - 1]);
                interp_ts - active_time[i]
            } else {
                active_time[j] - active_time[i]
            }
        } else {
            active_time[j] - active_time[i]
        };

        if !dt.is_finite() || dt <= 0.0 || best_sec.map_or(false, |b| dt >= b) {
            continue;
        }

        let win_median_gap = if target_m <= 1_500.0 && j > i {
            let steps = j - i;
            let sparse_steps = sparse_gap_prefix[j] - sparse_gap_prefix[i];
            if sparse_steps == 0 {
                Some(1.0)
            } else if sparse_steps * 2 > steps {
                Some(5.0)
            } else {
                let mut gaps = Vec::with_capacity(steps);
                for k in (i + 1)..=j {
                    let gap = points[k].timestamp_sec - points[k - 1].timestamp_sec;
                    if gap <= 15.0 {
                        gaps.push(gap);
                    }
                }
                if gaps.is_empty() {
                    None
                } else {
                    gaps.sort_by(|a, b| a.total_cmp(b));
                    let mid = gaps.len() / 2;
                    let med = if gaps.len() % 2 == 1 {
                        gaps[mid]
                    } else {
                        0.5 * (gaps[mid - 1] + gaps[mid])
                    };
                    Some(med)
                }
            }
        } else {
            None
        };

        let h_count = hr_cnt[j + 1] - hr_cnt[i];
        let seg_hr = if h_count > 0 {
            Some((hr_sum[j + 1] - hr_sum[i]) / h_count as f64)
        } else {
            None
        };
        let effective_hr = seg_hr.or(activity_avg_hr);

        let c_count = cad_cnt[j + 1] - cad_cnt[i];
        let seg_cad = if c_count > 0 {
            Some((cad_sum[j + 1] - cad_sum[i]) / c_count as f64)
        } else {
            None
        };

        if plausible_run_effort(target_m, dt, effective_hr)
            && !is_low_cadence_speed_spike(
                target_m,
                dt,
                resolved_avg_speed,
                seg_cad,
                resolved_act_cad,
            )
            && !is_sparse_1k_speed_drift(target_m, dt, resolved_avg_speed, win_median_gap)
        {
            best_sec = Some(dt);
            best_hr = seg_hr;
        }
    }

    let sec = best_sec?;
    Some((sec, best_hr))
}

fn format_hms(sec: f64) -> String {
    let total = sec.round().max(0.0) as i64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}
