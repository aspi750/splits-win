use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const APP_SERVICE: &str = "com.aspi.splits-coach";
pub const GARMIN_KEYRING_SERVICE: &str = "splits-coach-garmin-api-key";
pub const GARMIN_ACCOUNT: &str = "garmin-personal-api-key";
pub const GEMINI_ACCOUNT: &str = "gemini_api_key";
pub const UISERVER_ACCOUNT: &str = "uiserver-auth-token";
pub const INTERVALS_ICU_ACCOUNT: &str = "intervals_icu_api_key";
pub const DEFAULT_GEMINI_MODEL_ID: &str = "gemini-4-hydrogen";
pub const DEFAULT_GEMINI_THINKING_LEVEL: &str = "MEDIUM";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelScope {
    Background,
    Coach,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ThinkingLevel {
    Low,
    #[default]
    Medium,
    High,
}

impl ThinkingLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            ThinkingLevel::Low => "LOW",
            ThinkingLevel::Medium => "MEDIUM",
            ThinkingLevel::High => "HIGH",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Option<Self> {
        match raw.trim().to_uppercase().as_str() {
            "LOW" => Some(ThinkingLevel::Low),
            "MEDIUM" => Some(ThinkingLevel::Medium),
            "HIGH" => Some(ThinkingLevel::High),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSettings {
    pub global_model_id: String,
    pub global_thinking_level: ThinkingLevel,
    pub coach_model_override_id: Option<String>,
    pub coach_thinking_override: Option<ThinkingLevel>,
}

impl Default for ModelSettings {
    fn default() -> Self {
        Self {
            global_model_id: DEFAULT_GEMINI_MODEL_ID.to_string(),
            global_thinking_level: ThinkingLevel::Medium,
            coach_model_override_id: None,
            coach_thinking_override: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedModel {
    pub model_id: String,
    pub thinking_level: ThinkingLevel,
    pub is_override: bool,
}

pub fn validate_gemini_model_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed == "." || trimmed == ".." {
        return Err("Invalid Gemini model ID.".to_string());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!(
            "Invalid Gemini model ID '{trimmed}': only [A-Za-z0-9._-] allowed."
        ));
    }
    Ok(trimmed.to_string())
}

pub fn validate_iso_date(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.len() != 10 || NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").is_err() {
        return Err(format!(
            "Invalid date '{raw}' (expected YYYY-MM-DD)."
        ));
    }
    Ok(trimmed.to_string())
}

pub fn resolve_model(scope: ModelScope, settings: &ModelSettings) -> ResolvedModel {
    let global_id = {
        let trimmed = settings.global_model_id.trim();
        if trimmed.is_empty() {
            DEFAULT_GEMINI_MODEL_ID.to_string()
        } else {
            trimmed.to_string()
        }
    };
    match scope {
        ModelScope::Background => ResolvedModel {
            model_id: global_id,
            thinking_level: settings.global_thinking_level,
            is_override: false,
        },
        ModelScope::Coach => {
            let override_id = settings
                .coach_model_override_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let override_thinking = settings.coach_thinking_override;
            let is_override = override_id.is_some() || override_thinking.is_some();
            ResolvedModel {
                model_id: override_id.unwrap_or(global_id),
                thinking_level: override_thinking.unwrap_or(settings.global_thinking_level),
                is_override,
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FirstUseStage {
    #[default]
    Intake,
    ProfileApproval,
    HistorySync,
    PlanApproval,
    Active,
}

impl FirstUseStage {
    pub fn next(&self) -> Self {
        match self {
            FirstUseStage::Intake => FirstUseStage::ProfileApproval,
            FirstUseStage::ProfileApproval => FirstUseStage::HistorySync,
            FirstUseStage::HistorySync => FirstUseStage::PlanApproval,
            FirstUseStage::PlanApproval | FirstUseStage::Active => FirstUseStage::Active,
        }
    }

    pub fn is_guided(&self) -> bool {
        !matches!(self, FirstUseStage::Active)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntakeQueuedFile {
    pub id: String,
    pub file_name: String,
    pub relative_path: String,
    pub mime_type: String,
    pub kind: String,
    pub added_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirstUseFlowState {
    pub stage: FirstUseStage,
    #[serde(default = "default_true_flag")]
    pub auto_calibrate_after_first_sync: bool,
    #[serde(default)]
    pub queued_intake_files: Vec<IntakeQueuedFile>,
    #[serde(default)]
    pub history_summary_markdown: Option<String>,
    pub updated_at: String,
}

fn default_true_flag() -> bool {
    true
}

impl Default for FirstUseFlowState {
    fn default() -> Self {
        Self {
            stage: FirstUseStage::Intake,
            auto_calibrate_after_first_sync: true,
            queued_intake_files: Vec::new(),
            history_summary_markdown: None,
            updated_at: Utc::now().to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    #[default]
    SelfContained,
    ExternalServer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoachEngineMode {
    GeminiApi,
    ClipboardPacket,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GoalType {
    Race,
    BaseBuilding,
    #[default]
    GeneralFitness,
    ReturnFromInjury,
    ReturnToRunning,
    #[serde(rename = "couch_to_5k")]
    CouchTo5k,
    HybridHyrox,
}

impl GoalType {
    pub fn display_name(&self) -> &'static str {
        match self {
            GoalType::Race => "Target Race",
            GoalType::BaseBuilding => "Base Building",
            GoalType::GeneralFitness => "General Fitness",
            GoalType::ReturnFromInjury => "Return from Injury",
            GoalType::ReturnToRunning => "Back to Running (Re-Entry)",
            GoalType::CouchTo5k => "Couch to 5K (C25K)",
            GoalType::HybridHyrox => "Hyrox / Hybrid Athlete",
        }
    }

    pub fn is_reentry_or_starter(&self) -> bool {
        matches!(
            self,
            GoalType::ReturnFromInjury | GoalType::ReturnToRunning | GoalType::CouchTo5k
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AthleteSpecs {
    pub display_name: String,
    pub weight_kg: Option<f64>,
    #[serde(default)]
    pub weight_baseline_confirmed: bool,
    #[serde(rename = "maxHR")]
    pub max_hr: Option<i32>,
    #[serde(rename = "restingHRBaseline")]
    pub resting_hr_baseline: Option<i32>,
    #[serde(rename = "vt1CeilingBPM")]
    pub vt1_ceiling_bpm: Option<i32>,
    pub timezone_identifier: String,
}

impl Default for AthleteSpecs {
    fn default() -> Self {
        Self {
            display_name: String::new(),
            weight_kg: None,
            weight_baseline_confirmed: false,
            max_hr: None,
            resting_hr_baseline: None,
            vt1_ceiling_bpm: None,
            timezone_identifier: "UTC".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AthleteMedical {
    pub conditions_and_notes: String,
    #[serde(rename = "enforceEasyHRCeiling")]
    pub enforce_easy_hr_ceiling: bool,
    #[serde(rename = "easyHRCeilingBPM")]
    pub easy_hr_ceiling_bpm: Option<i32>,
    pub enforce_pace_floor: bool,
    pub min_pace_sec_per_km: Option<i32>,
    pub min_rest_hours_between_runs: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct HybridProfile {
    pub division: Option<String>,
    #[serde(default)]
    pub focus_stations: Vec<String>,
    pub weekly_hybrid_sessions_target: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AthleteObjective {
    pub goal_type: GoalType,
    pub race_name: Option<String>,
    pub race_distance_km: Option<f64>,
    pub race_date: Option<String>,
    pub target_time_description: Option<String>,
    #[serde(default)]
    pub hybrid_profile: Option<HybridProfile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrossTrainingModality {
    CyclingIndoor,
    CyclingOutdoor,
    Swimming,
    Elliptical,
    Rowing,
    Strength,
    MobilityYoga,
    Walking,
}

impl CrossTrainingModality {
    pub fn as_str(&self) -> &'static str {
        match self {
            CrossTrainingModality::CyclingIndoor => "cycling_indoor",
            CrossTrainingModality::CyclingOutdoor => "cycling_outdoor",
            CrossTrainingModality::Swimming => "swimming",
            CrossTrainingModality::Elliptical => "elliptical",
            CrossTrainingModality::Rowing => "rowing",
            CrossTrainingModality::Strength => "strength",
            CrossTrainingModality::MobilityYoga => "mobility_yoga",
            CrossTrainingModality::Walking => "walking",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            CrossTrainingModality::CyclingIndoor => "Indoor Cycling",
            CrossTrainingModality::CyclingOutdoor => "Outdoor Cycling",
            CrossTrainingModality::Swimming => "Swimming",
            CrossTrainingModality::Elliptical => "Elliptical",
            CrossTrainingModality::Rowing => "Rowing",
            CrossTrainingModality::Strength => "Strength Training",
            CrossTrainingModality::MobilityYoga => "Mobility & Yoga",
            CrossTrainingModality::Walking => "Walking",
        }
    }

    pub fn default_impact_level(&self) -> CrossTrainingImpactLevel {
        match self {
            CrossTrainingModality::CyclingIndoor
            | CrossTrainingModality::CyclingOutdoor
            | CrossTrainingModality::Swimming
            | CrossTrainingModality::Rowing
            | CrossTrainingModality::MobilityYoga => CrossTrainingImpactLevel::Zero,
            CrossTrainingModality::Elliptical | CrossTrainingModality::Walking => {
                CrossTrainingImpactLevel::Low
            }
            CrossTrainingModality::Strength => CrossTrainingImpactLevel::Moderate,
        }
    }

    pub fn default_hr_offset_bpm(&self) -> Option<i32> {
        match self {
            CrossTrainingModality::CyclingIndoor
            | CrossTrainingModality::CyclingOutdoor
            | CrossTrainingModality::Swimming => Some(-8),
            CrossTrainingModality::Elliptical | CrossTrainingModality::Rowing => Some(-5),
            CrossTrainingModality::Strength
            | CrossTrainingModality::MobilityYoga
            | CrossTrainingModality::Walking => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrossTrainingImpactLevel {
    Zero,
    Low,
    Moderate,
}

impl CrossTrainingImpactLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            CrossTrainingImpactLevel::Zero => "zero",
            CrossTrainingImpactLevel::Low => "low",
            CrossTrainingImpactLevel::Moderate => "moderate",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            CrossTrainingImpactLevel::Zero => "Zero Impact",
            CrossTrainingImpactLevel::Low => "Low Impact",
            CrossTrainingImpactLevel::Moderate => "Moderate Impact",
        }
    }
}

fn default_all_iso_weekdays() -> Vec<i32> {
    vec![1, 2, 3, 4, 5, 6, 7]
}

fn default_xt_max_sessions() -> i32 {
    2
}

fn default_xt_max_minutes() -> i32 {
    45
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CrossTrainingSlot {
    pub modality: CrossTrainingModality,
    pub available_days: Vec<i32>,
    pub max_sessions_per_week: i32,
    pub max_minutes_per_session: i32,
    pub hr_offset_bpm: Option<i32>,
    pub impact_level: CrossTrainingImpactLevel,
    pub equipment_notes: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CrossTrainingSlotDe {
    modality: CrossTrainingModality,
    #[serde(default = "default_all_iso_weekdays")]
    available_days: Vec<i32>,
    #[serde(default = "default_xt_max_sessions")]
    max_sessions_per_week: i32,
    #[serde(default = "default_xt_max_minutes")]
    max_minutes_per_session: i32,
    #[serde(default)]
    hr_offset_bpm: Option<i32>,
    #[serde(default)]
    impact_level: Option<CrossTrainingImpactLevel>,
    #[serde(default)]
    equipment_notes: String,
}

impl<'de> Deserialize<'de> for CrossTrainingSlot {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let de = CrossTrainingSlotDe::deserialize(deserializer)?;
        let impact_level = de
            .impact_level
            .unwrap_or_else(|| de.modality.default_impact_level());
        Ok(Self {
            modality: de.modality,
            available_days: de.available_days,
            max_sessions_per_week: de.max_sessions_per_week,
            max_minutes_per_session: de.max_minutes_per_session,
            hr_offset_bpm: de.hr_offset_bpm,
            impact_level,
            equipment_notes: de.equipment_notes,
        })
    }
}

impl CrossTrainingSlot {
    pub fn new(modality: CrossTrainingModality) -> Self {
        Self {
            modality,
            available_days: default_all_iso_weekdays(),
            max_sessions_per_week: default_xt_max_sessions(),
            max_minutes_per_session: default_xt_max_minutes(),
            hr_offset_bpm: modality.default_hr_offset_bpm(),
            impact_level: modality.default_impact_level(),
            equipment_notes: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AthleteAvailability {
    #[serde(default = "default_all_iso_weekdays")]
    pub available_days: Vec<i32>,
    pub preferred_long_run_day: Option<i32>,
    pub max_weekday_minutes: Option<i32>,
    #[serde(default)]
    pub cross_training_notes: String,
    #[serde(default, rename = "crossTrainingProfile")]
    pub cross_training_profile: Vec<CrossTrainingSlot>,
}

impl Default for AthleteAvailability {
    fn default() -> Self {
        Self {
            available_days: default_all_iso_weekdays(),
            preferred_long_run_day: Some(7),
            max_weekday_minutes: None,
            cross_training_notes: String::new(),
            cross_training_profile: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrainingDiscipline {
    #[default]
    Running,
    Hyrox,
    Hybrid,
}

impl TrainingDiscipline {
    pub fn display_name(&self) -> &'static str {
        match self {
            TrainingDiscipline::Running => "Running",
            TrainingDiscipline::Hyrox => "HYROX",
            TrainingDiscipline::Hybrid => "Hybrid (Mixed)",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AthleteConfig {
    pub specs: AthleteSpecs,
    pub medical: AthleteMedical,
    pub objective: AthleteObjective,
    pub availability: AthleteAvailability,
    #[serde(default)]
    pub discipline: Option<TrainingDiscipline>,
    pub updated_at: String,
}

impl Default for AthleteConfig {
    fn default() -> Self {
        Self {
            specs: AthleteSpecs::default(),
            medical: AthleteMedical::default(),
            objective: AthleteObjective::default(),
            availability: AthleteAvailability::default(),
            discipline: Some(TrainingDiscipline::Running),
            updated_at: Utc::now().to_rfc3339(),
        }
    }
}

pub const RHR_SOURCE_ROLLING_30D_MEDIAN: &str = "rolling_30d_median";
pub const RHR_SOURCE_MANUAL_OVERRIDE: &str = "manual_override";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedRhrBaseline {
    pub bpm: i32,
    pub source: &'static str,
}

impl AthleteConfig {
    pub fn resolved_discipline(&self) -> TrainingDiscipline {
        if let Some(d) = self.discipline {
            return d;
        }
        if self.objective.goal_type == GoalType::HybridHyrox || self.objective.hybrid_profile.is_some() {
            TrainingDiscipline::Hybrid
        } else {
            TrainingDiscipline::Running
        }
    }

    pub fn set_discipline(&mut self, next: TrainingDiscipline) {
        self.discipline = Some(next);
        match next {
            TrainingDiscipline::Running => {
                if self.objective.goal_type == GoalType::HybridHyrox {
                    self.objective.goal_type = GoalType::Race;
                }
            }
            TrainingDiscipline::Hyrox | TrainingDiscipline::Hybrid => {
                self.objective.goal_type = GoalType::HybridHyrox;
            }
        }
    }
    /// Computes the median of valid resting HR entries across the trailing 30 days,
    /// requiring at least 5 valid days (`CONTRACT.md §2.1`).
    pub fn calibrated_resting_hr(samples: &[(DateTime<Utc>, Option<i32>)], reference_date: DateTime<Utc>) -> Option<i32> {
        let window_start = reference_date - Duration::days(30);
        let mut valid: Vec<i32> = samples
            .iter()
            .filter_map(|(date, rhr)| {
                if *date >= window_start && *date <= reference_date {
                    rhr.filter(|&v| v > 0)
                } else {
                    None
                }
            })
            .collect();
        if valid.len() < 5 {
            return None;
        }
        valid.sort_unstable();
        let mid = valid.len() / 2;
        if valid.len() % 2 == 0 {
            Some(((valid[mid - 1] + valid[mid]) as f64 / 2.0).round() as i32)
        } else {
            Some(valid[mid])
        }
    }

    pub fn resolved_resting_hr_baseline(
        &self,
        samples: &[(DateTime<Utc>, Option<i32>)],
        reference_date: DateTime<Utc>,
    ) -> Option<ResolvedRhrBaseline> {
        if let Some(explicit) = self.specs.resting_hr_baseline.filter(|&v| v > 0) {
            return Some(ResolvedRhrBaseline {
                bpm: explicit,
                source: RHR_SOURCE_MANUAL_OVERRIDE,
            });
        }
        let median = Self::calibrated_resting_hr(samples, reference_date)?;
        Some(ResolvedRhrBaseline {
            bpm: median,
            source: RHR_SOURCE_ROLLING_30D_MEDIAN,
        })
    }

    pub fn effective_resting_hr_baseline(&self, samples: &[(DateTime<Utc>, Option<i32>)], reference_date: DateTime<Utc>) -> Option<i32> {
        self.resolved_resting_hr_baseline(samples, reference_date)
            .map(|r| r.bpm)
    }

    pub fn format_pace(seconds_per_km: i32) -> String {
        let mins = seconds_per_km / 60;
        let secs = seconds_per_km % 60;
        format!("{mins}:{secs:02}")
    }

    pub fn iso_weekday_short_name(iso_day: i32) -> Option<&'static str> {
        match iso_day {
            1 => Some("Mon"),
            2 => Some("Tue"),
            3 => Some("Wed"),
            4 => Some("Thu"),
            5 => Some("Fri"),
            6 => Some("Sat"),
            7 => Some("Sun"),
            _ => None,
        }
    }

    pub fn prompt_summary(&self, effective_rhr: Option<i32>) -> String {
        self.render_prompt_summary(true, Utc::now(), effective_rhr)
    }

    /// Renders a byte-stable athlete summary suitable for cached `systemInstruction` prefixes
    /// (omits volatile `(N days out)` countdowns and runtime 30-day RHR calculations).
    pub fn static_prompt_summary(&self) -> String {
        self.render_prompt_summary(false, Utc::now(), None)
    }

    fn render_prompt_summary(
        &self,
        include_race_countdown: bool,
        reference_date: DateTime<Utc>,
        effective_rhr: Option<i32>,
    ) -> String {
        let mut lines = Vec::new();
        let name = self.specs.display_name.trim();
        if !name.is_empty() {
            lines.push(format!("- Athlete: {name}"));
        }
        lines.push(format!("- Training discipline: {}", self.resolved_discipline().display_name()));
        if let Some(w) = self.specs.weight_kg.filter(|&w| w > 0.0) {
            lines.push(format!("- Weight: {w:.1} kg"));
        }
        if let Some(m) = self.specs.max_hr.filter(|&m| m > 0) {
            lines.push(format!("- Max HR: {m} bpm"));
        }
        if let Some(rhr) = effective_rhr.or(self.specs.resting_hr_baseline).filter(|&r| r > 0) {
            let is_manual = self.specs.resting_hr_baseline.filter(|&v| v > 0).is_some();
            let source = if is_manual { "configured" } else { "30d median" };
            let provenance = if is_manual {
                RHR_SOURCE_MANUAL_OVERRIDE
            } else {
                RHR_SOURCE_ROLLING_30D_MEDIAN
            };
            lines.push(format!(
                "- Resting HR baseline: {rhr} bpm ({source}) [rhr_baseline_source: {provenance}]"
            ));
        }
        if let Some(vt1) = self.specs.vt1_ceiling_bpm.filter(|&v| v > 0) {
            lines.push(format!("- VT1 aerobic ceiling: {vt1} bpm"));
        }
        lines.push(format!("- Timezone: {}", self.specs.timezone_identifier));

        let notes = self.medical.conditions_and_notes.trim();
        if !notes.is_empty() {
            lines.push(format!("- Medical & injury notes: {notes}"));
        }
        if self.medical.enforce_easy_hr_ceiling {
            if let Some(c) = self.medical.easy_hr_ceiling_bpm.filter(|&v| v > 0) {
                lines.push(format!("- Enforced easy HR ceiling: {c} bpm"));
            }
        }
        if self.medical.enforce_pace_floor {
            if let Some(p) = self.medical.min_pace_sec_per_km.filter(|&v| v > 0) {
                lines.push(format!("- Enforced pace floor: {}/km (do not run faster)", Self::format_pace(p)));
            }
        }
        if let Some(rest) = self.medical.min_rest_hours_between_runs.filter(|&v| v > 0) {
            lines.push(format!("- Minimum rest between runs: {rest} hours"));
        }

        let mut goal_parts = vec![self.objective.goal_type.display_name().to_string()];
        if let Some(rn) = self.objective.race_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            goal_parts.push(rn.to_string());
        }
        if let Some(dist) = self.objective.race_distance_km.filter(|&d| d > 0.0) {
            goal_parts.push(format!("{dist:.1} km"));
        }
        if let Some(race_date_raw) = self.objective.race_date.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let parsed_date = DateTime::parse_from_rfc3339(race_date_raw)
                .ok()
                .map(|dt| dt.date_naive())
                .or_else(|| {
                    race_date_raw
                        .get(..10)
                        .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
                });
            if let Some(nd) = parsed_date {
                let date_str = nd.format("%Y-%m-%d").to_string();
                if include_race_countdown {
                    let days = (nd - reference_date.date_naive()).num_days();
                    goal_parts.push(format!("on {date_str} ({days} days out)"));
                } else {
                    goal_parts.push(format!("on {date_str}"));
                }
            } else {
                goal_parts.push(format!("on {race_date_raw}"));
            }
        }
        if let Some(t) = self.objective.target_time_description.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            goal_parts.push(format!("target: {t}"));
        }
        lines.push(format!("- Objective: {}", goal_parts.join(" · ")));

        if self.objective.goal_type == GoalType::HybridHyrox {
            if let Some(ref hybrid) = self.objective.hybrid_profile {
                let mut hybrid_parts = Vec::new();
                if let Some(div) = hybrid.division.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    hybrid_parts.push(format!("Division: {div}"));
                }
                if !hybrid.focus_stations.is_empty() {
                    hybrid_parts.push(format!("Focus stations: {}", hybrid.focus_stations.join(", ")));
                }
                if let Some(target) = hybrid.weekly_hybrid_sessions_target.filter(|&v| v > 0) {
                    hybrid_parts.push(format!("Hybrid sessions/wk: {target}"));
                }
                if !hybrid_parts.is_empty() {
                    lines.push(format!("- Hybrid profile: {}", hybrid_parts.join(" · ")));
                }
            }
        }

        if !self.availability.available_days.is_empty() {
            let mut days = self.availability.available_days.clone();
            days.sort_unstable();
            let names: Vec<&str> = days.into_iter().filter_map(Self::iso_weekday_short_name).collect();
            if !names.is_empty() {
                lines.push(format!("- Available training days: {}", names.join(", ")));
            }
        }
        if let Some(ld) = self.availability.preferred_long_run_day.and_then(Self::iso_weekday_short_name) {
            lines.push(format!("- Preferred long run day: {ld}"));
        }
        if let Some(mm) = self.availability.max_weekday_minutes.filter(|&v| v > 0) {
            lines.push(format!("- Max weekday session duration: {mm} min"));
        }
        let cross = self.availability.cross_training_notes.trim();
        if !cross.is_empty() {
            lines.push(format!("- Cross-training notes: {cross}"));
        }
        if !self.availability.cross_training_profile.is_empty() {
            let slot_descriptions: Vec<String> = self
                .availability
                .cross_training_profile
                .iter()
                .map(|slot| {
                    let mut days = slot.available_days.clone();
                    days.sort_unstable();
                    let day_names: Vec<&str> =
                        days.into_iter().filter_map(Self::iso_weekday_short_name).collect();
                    let days_str = if day_names.is_empty() {
                        "any day".to_string()
                    } else {
                        day_names.join("/")
                    };
                    let hr_offset_str = slot
                        .hr_offset_bpm
                        .map(|off| format!(", HR offset {off:+} bpm"))
                        .unwrap_or_default();
                    let equip = slot.equipment_notes.trim();
                    let equip_suffix = if equip.is_empty() {
                        String::new()
                    } else {
                        format!(" ({equip})")
                    };
                    format!(
                        "{} [{} impact, {}, max {}x/wk · {} min{}]{}",
                        slot.modality.display_name(),
                        slot.impact_level.as_str(),
                        days_str,
                        slot.max_sessions_per_week,
                        slot.max_minutes_per_session,
                        hr_offset_str,
                        equip_suffix
                    )
                })
                .collect();
            lines.push(format!(
                "- Cross-training modalities: {}",
                slot_descriptions.join("; ")
            ));
        }
        lines.join("\n")
    }
}

// MARK: - ReadinessState & AuthoritativeTarget (`CONTRACT.md §2.2-2.3`)

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadinessState {
    pub version: i32,
    pub updated_at: String,
    pub updated_by: String,
    pub date: String,
    pub gatekeeper: ReadinessGatekeeper,
    pub plan_context: ReadinessPlanContext,
    pub shoe_eligibility: ReadinessShoeEligibility,
    pub telemetry_provenance: TelemetryProvenance,
    pub prescription_summary: PrescriptionSummary,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadinessGatekeeper {
    pub run_permitted: bool,
    pub hard_blocks: Vec<String>,
    pub caution_flags: Vec<String>,
    pub hours_since_last_run: f64,
    pub rolling_7d_km: f64,
    pub rolling_7d_runs: i32,
    pub remaining_weekly_budget_km: f64,
    pub effective_today_max_km: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolling_7d_xt_mins: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolling_7d_systemic_load: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hours_since_last_heavy_xt: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadinessPlanContext {
    pub source: String,
    pub revision: i32,
    pub mesocycle_phase: String,
    pub walk_hr_cap_bpm: i32,
    pub today_planned_session: Option<PlannedSessionSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedSessionSnapshot {
    pub id: String,
    pub date: String,
    #[serde(rename = "type")]
    pub session_type: String,
    pub target: PlanTargetRange,
    pub hr_cap_bpm: i32,
    pub shoe_constraints: Vec<String>,
    pub alternatives: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpe_cap: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanTargetRange {
    pub duration_min: Vec<f64>,
    pub distance_km: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadinessShoeEligibility {
    pub source: Option<String>,
    pub revision: Option<i32>,
    pub eligible_run_shoes: Vec<String>,
    pub gated_shoes: Vec<String>,
    pub blocked_shoes: Vec<String>,
    pub non_run_footwear: Vec<String>,
    pub plan_shoe_constraints: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetryProvenance {
    pub source: String,
    pub date: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rhr_baseline_bpm: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rhr_baseline_source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrescriptionSummary {
    pub decision: String,
    pub distance_km: f64,
    pub duration_mins: i32,
    pub shoe_platform: String,
    pub hr_ceiling_bpm: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuthoritativeTarget {
    pub generated_at: Option<String>,
    pub evaluation_date: Option<String>,
    pub day_of_week: Option<String>,
    pub overall_readiness_summary: Option<String>,
    pub deterministic_metrics: Option<DeterministicMetrics>,
    pub prescription: Option<Prescription>,
    #[serde(alias = "secondary_observation")]
    pub fitbit_observation: Option<SecondaryObservation>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeterministicMetrics {
    pub run_permitted_by_gatekeeper: bool,
    pub hours_since_last_run: Option<f64>,
    pub rolling_7d_km: Option<f64>,
    pub rolling_7d_runs: Option<i32>,
    pub remaining_7d_budget_km: Option<f64>,
    pub hard_blocks: Vec<String>,
    pub caution_flags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rhr_baseline_bpm: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rhr_baseline_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolling_7d_xt_mins: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolling_7d_systemic_load: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hours_since_last_heavy_xt: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Prescription {
    pub status_badge: Option<String>,
    pub decision: Option<String>,
    pub prescribed_title: Option<String>,
    pub distance_km: Option<f64>,
    pub duration_mins: Option<i32>,
    pub shoe_platform: Option<String>,
    pub hr_ceiling_bpm: Option<i32>,
    pub cadence_target_spm: Option<String>,
    pub execution_structure: Option<String>,
    pub autonomic_and_load_audit: Option<String>,
    pub biomechanical_guardrails_checklist: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecondaryObservation {
    pub available: bool,
    pub device_name: Option<String>,
    pub hrv: Option<SecondaryMetric>,
    pub resting_hr: Option<SecondaryMetric>,
    pub sleep: Option<SecondarySleep>,
    pub disclaimer: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecondaryMetric {
    pub value: Option<f64>,
    pub unit: Option<String>,
    pub date: Option<String>,
    pub status: Option<String>,
    pub provenance: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecondarySleep {
    pub date: Option<String>,
    pub asleep_duration_minutes: Option<f64>,
    pub session_duration_minutes: Option<f64>,
    pub status: Option<String>,
    pub provenance: Option<String>,
}

// MARK: - PlanFile, GearInventoryFile, OutcomesFile, CalibrationFile (`CONTRACT.md §2.4`)

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunTypology {
    RunWalkReentry,
    EasyAerobic,
    LongRun,
    HillWork,
    TempoVt2,
    SpeedIntervals,
    TrailRun,
    CrossTrainAerobic,
    Strength,
    MobilityRecovery,
}

impl RunTypology {
    pub fn as_str(&self) -> &'static str {
        match self {
            RunTypology::RunWalkReentry => "run_walk_reentry",
            RunTypology::EasyAerobic => "easy_aerobic",
            RunTypology::LongRun => "long_run",
            RunTypology::HillWork => "hill_work",
            RunTypology::TempoVt2 => "tempo_vt2",
            RunTypology::SpeedIntervals => "speed_intervals",
            RunTypology::TrailRun => "trail_run",
            RunTypology::CrossTrainAerobic => "cross_train_aerobic",
            RunTypology::Strength => "strength",
            RunTypology::MobilityRecovery => "mobility_recovery",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            RunTypology::RunWalkReentry => "Run-Walk Re-entry",
            RunTypology::EasyAerobic => "Easy Aerobic (Z2)",
            RunTypology::LongRun => "Long Run",
            RunTypology::HillWork => "Hill Work",
            RunTypology::TempoVt2 => "Tempo (VT2)",
            RunTypology::SpeedIntervals => "Speed Intervals (Z4/Z5)",
            RunTypology::TrailRun => "Trail Run",
            RunTypology::CrossTrainAerobic => "Aerobic Cross-Training",
            RunTypology::Strength => "Strength Training",
            RunTypology::MobilityRecovery => "Mobility & Recovery",
        }
    }

    pub fn is_running_session(&self) -> bool {
        matches!(
            self,
            RunTypology::RunWalkReentry
                | RunTypology::EasyAerobic
                | RunTypology::LongRun
                | RunTypology::HillWork
                | RunTypology::TempoVt2
                | RunTypology::SpeedIntervals
                | RunTypology::TrailRun
        )
    }

    pub fn from_str_lossy(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "run_walk_reentry" => Some(RunTypology::RunWalkReentry),
            "easy_aerobic" => Some(RunTypology::EasyAerobic),
            "long_run" => Some(RunTypology::LongRun),
            "hill_work" => Some(RunTypology::HillWork),
            "tempo_vt2" => Some(RunTypology::TempoVt2),
            "speed_intervals" => Some(RunTypology::SpeedIntervals),
            "trail_run" => Some(RunTypology::TrailRun),
            "cross_train_aerobic" => Some(RunTypology::CrossTrainAerobic),
            "strength" => Some(RunTypology::Strength),
            "mobility_recovery" => Some(RunTypology::MobilityRecovery),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Valid,
    Provisional,
    Expired,
    None,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanDateRange {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanEnvelope {
    pub max_weekly_km: f64,
    pub max_single_run_km: f64,
    pub mesocycle_phase: String,
    pub min_hours_between_runs: f64,
    pub walk_hr_cap_bpm: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanSession {
    pub id: String,
    pub date: String,
    #[serde(rename = "type")]
    pub session_type: RunTypology,
    pub target: PlanTargetRange,
    pub hr_cap_bpm: i32,
    pub shoe_constraints: Vec<String>,
    pub alternatives: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpe_cap: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

impl PlanSession {
    pub fn resolved_title(&self) -> String {
        if let Some(t) = self.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return t.to_string();
        }
        if let Some(p) = self.purpose.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return p.to_string();
        }
        self.session_type.display_name().to_string()
    }

    pub fn resolved_notes(&self) -> Option<String> {
        if let Some(n) = self.notes.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(n.to_string());
        }
        if let Some(t) = self.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(p) = self.purpose.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if !p.eq_ignore_ascii_case(t) {
                    return Some(p.to_string());
                }
            }
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanFile {
    pub version: i32,
    pub revision: i32,
    pub updated_at: String,
    pub updated_by: String,
    pub covers: PlanDateRange,
    pub status: PlanStatus,
    pub envelope: PlanEnvelope,
    pub sessions: Vec<PlanSession>,
}

impl PlanFile {
    /// Deterministic auto-rollover (`CONTRACT.md §2.4`): when `covers.to < today` (`YYYY-MM-DD`),
    /// shifts `covers.from`, `covers.to`, `session.date`, and date-prefixed `session.id` forward
    /// by `+7 * ceil((today - covers.to).days / 7)` days (minimum 1 week), preserves `envelope`
    /// and all session parameters, marks `status = PlanStatus::Provisional`, `updated_by = "auto-rollover"`,
    /// sets `updated_at = now_iso`, and increments `revision += 1`. Returns `None` if not expired.
    pub fn rollover_if_expired(&self, today: &str, now_iso: &str) -> Option<PlanFile> {
        let today_date = NaiveDate::parse_from_str(today, "%Y-%m-%d").ok()?;
        let from_date = NaiveDate::parse_from_str(&self.covers.from, "%Y-%m-%d").ok()?;
        let to_date = NaiveDate::parse_from_str(&self.covers.to, "%Y-%m-%d").ok()?;

        let days_expired = (today_date - to_date).num_days();
        if days_expired <= 0 {
            return None;
        }

        let weeks_to_shift = ((days_expired + 6) / 7).max(1);
        let shift = Duration::days(7 * weeks_to_shift);

        let mut rolled = self.clone();
        rolled.covers = PlanDateRange {
            from: (from_date + shift).format("%Y-%m-%d").to_string(),
            to: (to_date + shift).format("%Y-%m-%d").to_string(),
        };
        rolled.sessions = self
            .sessions
            .iter()
            .map(|session| {
                let mut updated = session.clone();
                if let Ok(old_session_date) = NaiveDate::parse_from_str(&session.date, "%Y-%m-%d") {
                    let new_date = (old_session_date + shift).format("%Y-%m-%d").to_string();
                    if let Some(suffix) = session.id.strip_prefix(&session.date) {
                        updated.id = format!("{new_date}{suffix}");
                    } else if session.id.len() >= 10
                        && session.id.is_char_boundary(10)
                        && NaiveDate::parse_from_str(&session.id[..10], "%Y-%m-%d").is_ok()
                    {
                        updated.id = format!("{new_date}{}", &session.id[10..]);
                    }
                    updated.date = new_date;
                }
                updated
            })
            .collect();
        rolled.status = PlanStatus::Provisional;
        rolled.updated_by = "auto-rollover".to_string();
        rolled.updated_at = now_iso.to_string();
        rolled.revision += 1;
        Some(rolled)
    }
}

pub fn rollover_plan_if_expired(plan: &PlanFile, today: &str, now_iso: &str) -> Option<PlanFile> {
    plan.rollover_if_expired(today, now_iso)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutcomeEntry {
    pub session_id: String,
    pub date: String,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_inputs: Option<HashMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prescription_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutcomesFile {
    pub version: i32,
    pub revision: i32,
    pub updated_at: String,
    pub updated_by: String,
    #[serde(default)]
    pub entries: Vec<OutcomeEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GearGarminMeta {
    pub name: Option<String>,
    pub brand: Option<String>,
    pub model: Option<String>,
    pub gear_type: Option<String>,
    pub status: Option<String>,
    pub distance_used_m: Option<f64>,
    pub activities_linked: Option<i32>,
    pub max_usage_distance_m: Option<f64>,
    pub first_use: Option<String>,
    pub retrieved_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum GearEligibility {
    Detailed {
        status: String,
        decided_on: Option<String>,
        decided_with: Option<String>,
        reason: Option<String>,
    },
    Simple(String),
}

impl GearEligibility {
    pub fn status(&self) -> &str {
        match self {
            GearEligibility::Detailed { status, .. } => status,
            GearEligibility::Simple(s) => s,
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            GearEligibility::Detailed { reason, .. } => reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            GearEligibility::Simple(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GearItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub garmin: Option<GearGarminMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eligibility: Option<GearEligibility>,
    #[serde(default, alias = "pendingNaming", skip_serializing_if = "Option::is_none")]
    pub pending_naming: Option<bool>,
    #[serde(
        default,
        alias = "retirementThresholdKm",
        skip_serializing_if = "Option::is_none"
    )]
    pub retirement_threshold_km: Option<f64>,
    #[serde(default, alias = "initialKm", skip_serializing_if = "Option::is_none")]
    pub initial_km: Option<f64>,
    #[serde(default, alias = "gateReason", skip_serializing_if = "Option::is_none")]
    pub gate_reason: Option<String>,
}

impl GearItem {
    pub fn non_blank_display_name(&self) -> Option<String> {
        [
            self.alias.as_deref(),
            self.garmin.as_ref().and_then(|g| g.name.as_deref()),
            self.garmin.as_ref().and_then(|g| g.model.as_deref()),
            self.garmin.as_ref().and_then(|g| g.brand.as_deref()),
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_string)
    }

    pub fn display_name(&self) -> String {
        self.non_blank_display_name()
            .unwrap_or_else(|| "Unnamed Shoe".to_string())
    }

    pub fn canonical_status(&self) -> &'static str {
        match self
            .eligibility
            .as_ref()
            .map(|e| e.status().trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("eligible") => "eligible",
            Some("gated") => "gated",
            Some("retired") | Some("blocked") | Some("not_eligible") => "retired",
            _ => {
                if self
                    .garmin
                    .as_ref()
                    .and_then(|g| g.status.as_deref())
                    .map(|s| s.trim().eq_ignore_ascii_case("RETIRED"))
                    .unwrap_or(false)
                {
                    "retired"
                } else {
                    "gated"
                }
            }
        }
    }

    pub fn footwear_status(&self) -> &'static str {
        self.canonical_status()
    }

    pub fn resolved_retirement_threshold_km(&self) -> f64 {
        if let Some(t) = self.retirement_threshold_km.filter(|&v| v > 0.0) {
            return t;
        }
        if let Some(m) = self
            .garmin
            .as_ref()
            .and_then(|g| g.max_usage_distance_m)
            .filter(|&v| v > 0.0)
        {
            return m / 1000.0;
        }
        600.0
    }

    pub fn resolved_initial_km(&self) -> f64 {
        self.initial_km.unwrap_or(0.0).max(0.0)
    }

    pub fn resolved_gate_reason(&self) -> Option<String> {
        self.gate_reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| self.eligibility.as_ref().and_then(|e| e.reason()).map(str::to_string))
    }

    pub fn is_pending_naming(&self) -> bool {
        self.pending_naming == Some(true)
    }

    pub fn match_candidates(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut push_unique = |raw: Option<&str>| {
            if let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) {
                if !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(s)) {
                    out.push(s.to_string());
                }
            }
        };
        push_unique(self.alias.as_deref());
        if let Some(g) = &self.garmin {
            push_unique(g.name.as_deref());
            push_unique(g.model.as_deref());
            push_unique(g.brand.as_deref());
            if let (Some(brand), Some(model)) = (
                g.brand.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                g.model.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            ) {
                let combined = format!("{brand} {model}");
                push_unique(Some(&combined));
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GearPendingItem {
    pub uuid: String,
    pub first_seen_activity_id: i64,
    pub first_seen_date: String,
    #[serde(default)]
    pub asked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GearInventoryFile {
    pub version: i32,
    pub revision: i32,
    pub updated_at: String,
    pub updated_by: String,
    #[serde(default)]
    pub items: HashMap<String, GearItem>,
    #[serde(default)]
    pub pending: Vec<GearPendingItem>,
}

pub fn default_temp_source() -> String {
    "watch_internal".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SportFamily {
    Running,
    Swimming,
    Cycling,
    StrengthHiit,
    OtherCardio,
}

impl SportFamily {
    pub fn as_str(&self) -> &'static str {
        match self {
            SportFamily::Running => "running",
            SportFamily::Swimming => "swimming",
            SportFamily::Cycling => "cycling",
            SportFamily::StrengthHiit => "strength_hiit",
            SportFamily::OtherCardio => "other_cardio",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            SportFamily::Running => "Running",
            SportFamily::Swimming => "Swimming",
            SportFamily::Cycling => "Cycling",
            SportFamily::StrengthHiit => "Strength / HIIT",
            SportFamily::OtherCardio => "Cardio / Cross-Training",
        }
    }
}

pub fn classify_sport_family(type_key: &str) -> SportFamily {
    let k = type_key.trim().to_lowercase();
    if k.contains("swim")
        || matches!(
            k.as_str(),
            "open_water" | "pool_swim" | "lap_swimming" | "open_water_swimming"
        )
    {
        SportFamily::Swimming
    } else if k.contains("cycl") || k.contains("bik") || k.contains("ride") {
        SportFamily::Cycling
    } else if k.contains("run") || k.contains("jog") || matches!(k.as_str(), "treadmill" | "track") {
        SportFamily::Running
    } else if k.contains("strength")
        || k.contains("hiit")
        || k.contains("gym")
        || k.contains("crossfit")
        || k.contains("functional")
        || k.contains("weight")
        || k.contains("pilates")
        || k.contains("yoga")
        || k.contains("mobility")
        || k.contains("breathwork")
        || k.contains("core")
    {
        SportFamily::StrengthHiit
    } else {
        SportFamily::OtherCardio
    }
}

pub fn is_water_sport(type_key: &str) -> bool {
    let k = type_key.trim().to_lowercase();
    k.contains("swim")
        || k.contains("surf")
        || k.contains("paddleboard")
        || k.contains("kayak")
        || k.contains("canoe")
        || k.contains("water")
        || k.contains("pool_swim")
        || k.contains("open_water")
        || k.contains("snorkel")
        || k.contains("dive")
        || k.contains("kitesurf")
        || k.contains("windsurf")
        || k.contains("wakeboard")
        || k == "sup"
        || k.contains("stand_up_paddle")
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct OrthopedicCheckIn {
    pub left_achilles: i32,
    pub lumbar_sciatica: i32,
    pub right_ankle: i32,
    pub calves_soleus: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PostRunContext {
    pub shoe_model: String,
    pub shoe_size: String,
    pub pre_run_weight_kg: Option<f64>,
    pub post_run_weight_kg: Option<f64>,
    pub fluid_consumed_ml: Option<f64>,
    pub net_fluid_deficit_kg: Option<f64>,
    pub net_sweat_rate_l_hr: Option<f64>,
    pub orthopedic: OrthopedicCheckIn,
    #[serde(default)]
    pub pre_weight_manually_edited: bool,
    #[serde(default)]
    pub post_weight_manually_edited: bool,
    #[serde(default)]
    pub fluid_intake_confirmed: bool,
    #[serde(default)]
    pub weight_source: Option<String>,
    #[serde(default)]
    pub sweat_status: Option<String>,
    #[serde(default)]
    pub provisional_sweat_rate_l_hr: Option<f64>,
    #[serde(default)]
    pub final_sweat_rate_l_hr: Option<f64>,
    #[serde(default)]
    pub tempe_sensor_used: Option<bool>,
    #[serde(default)]
    pub pre_weigh_in_offset_min: Option<i32>,
    #[serde(default)]
    pub post_weigh_in_offset_min: Option<i32>,
    #[serde(default)]
    pub garmin_notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpe: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_feel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub technique_notes: Option<String>,
}

impl PostRunContext {
    pub fn without_sweat_metrics(mut self) -> Self {
        self.pre_run_weight_kg = None;
        self.post_run_weight_kg = None;
        self.fluid_consumed_ml = None;
        self.net_fluid_deficit_kg = None;
        self.net_sweat_rate_l_hr = None;
        self.fluid_intake_confirmed = false;
        self.weight_source = None;
        self.sweat_status = None;
        self.provisional_sweat_rate_l_hr = None;
        self.final_sweat_rate_l_hr = None;
        self.tempe_sensor_used = None;
        self.pre_weigh_in_offset_min = None;
        self.post_weigh_in_offset_min = None;
        self
    }

    pub fn effective_temp_source(&self, fit_temp_source: Option<&str>) -> String {
        if fit_temp_source == Some("garmin_tempe_fit") {
            return "garmin_tempe_fit".to_string();
        }
        if self.tempe_sensor_used == Some(true) {
            return "user_confirmed_tempe".to_string();
        }
        "watch_internal".to_string()
    }

    pub fn with_computed_sweat(mut self, duration_sec: f64) -> Self {
        if let (Some(pre), Some(post)) = (self.pre_run_weight_kg, self.post_run_weight_kg) {
            if pre > 0.0 && post > 0.0 {
                let raw_prov_deficit = pre - post;
                let prov_deficit_opt = if raw_prov_deficit >= 0.0 {
                    Some((raw_prov_deficit * 100.0).round() / 100.0)
                } else {
                    None
                };
                let prov_rate = prov_deficit_opt.and_then(|prov_deficit| {
                    if duration_sec > 60.0 {
                        let hrs = duration_sec / 3600.0;
                        Some(((prov_deficit / hrs) * 100.0).round() / 100.0)
                    } else {
                        None
                    }
                });
                self.provisional_sweat_rate_l_hr = prov_rate;

                if self.fluid_intake_confirmed {
                    let fluid_l = self.fluid_consumed_ml.unwrap_or(0.0).max(0.0) / 1000.0;
                    let raw_fin_deficit = pre - post + fluid_l;
                    if raw_fin_deficit >= 0.0 {
                        let fin_deficit = (raw_fin_deficit * 100.0).round() / 100.0;
                        self.net_fluid_deficit_kg = Some(fin_deficit);
                        if duration_sec > 60.0 {
                            let hrs = duration_sec / 3600.0;
                            let rate = ((fin_deficit / hrs) * 100.0).round() / 100.0;
                            self.final_sweat_rate_l_hr = Some(rate);
                            self.net_sweat_rate_l_hr = Some(rate);
                        } else {
                            self.final_sweat_rate_l_hr = None;
                            self.net_sweat_rate_l_hr = None;
                        }
                        self.sweat_status = Some("final_verified".to_string());
                    } else {
                        self.net_fluid_deficit_kg = None;
                        self.final_sweat_rate_l_hr = None;
                        self.net_sweat_rate_l_hr = None;
                        self.sweat_status = None;
                    }
                } else if let Some(prov_deficit) = prov_deficit_opt {
                    self.net_fluid_deficit_kg = Some(prov_deficit);
                    self.final_sweat_rate_l_hr = None;
                    self.net_sweat_rate_l_hr = prov_rate;
                    self.sweat_status = Some("provisional_no_intake".to_string());
                } else {
                    self.net_fluid_deficit_kg = None;
                    self.final_sweat_rate_l_hr = None;
                    self.net_sweat_rate_l_hr = None;
                    self.sweat_status = None;
                }
                return self;
            }
        }
        self.net_fluid_deficit_kg = None;
        self.net_sweat_rate_l_hr = None;
        self.provisional_sweat_rate_l_hr = None;
        self.final_sweat_rate_l_hr = None;
        self.sweat_status = None;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeightEntry {
    pub timestamp_epoch_sec: i64,
    pub timestamp_iso: String,
    pub weight_kg: f64,
    pub body_fat_pct: Option<f64>,
    pub body_water_pct: Option<f64>,
    pub muscle_mass_kg: Option<f64>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedWeight {
    pub weight_kg: f64,
    pub source: String,
    pub is_provisional: bool,
}

pub mod scale_matcher {
    use super::{is_water_sport, ActivityRecord, PostRunContext, ResolvedWeight, WeightEntry};
    use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Timelike, Utc};

    pub const BASELINE_RECENCY_SECS: i64 = 14 * 86_400;

    pub fn is_fresh_baseline(entry: &WeightEntry, now_epoch: i64) -> bool {
        now_epoch - entry.timestamp_epoch_sec <= BASELINE_RECENCY_SECS
    }

    pub fn is_midnight_placeholder(epoch_sec: i64) -> bool {
        let utc_mod = ((epoch_sec % 86_400) + 86_400) % 86_400;
        if utc_mod == 0 {
            return true;
        }
        if let Some(dt) = DateTime::<Utc>::from_timestamp(epoch_sec, 0) {
            let local_dt = dt.with_timezone(&Local);
            return local_dt.hour() == 0 && local_dt.minute() == 0 && local_dt.second() == 0;
        }
        false
    }

    pub fn parse_activity_epoch_sec(raw: &str) -> Option<i64> {
        let trimmed = raw.trim();
        if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
            return Some(dt.with_timezone(&Utc).timestamp());
        }
        let prefix = trimmed.chars().take(19).collect::<String>();
        for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S"] {
            if let Ok(ndt) = NaiveDateTime::parse_from_str(&prefix, fmt) {
                if let Some(local_dt) = Local.from_local_datetime(&ndt).single() {
                    return Some(local_dt.with_timezone(&Utc).timestamp());
                }
                return Some(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc).timestamp());
            }
        }
        None
    }

    pub fn activity_windows(activities: &[ActivityRecord]) -> Vec<(i64, i64)> {
        activities
            .iter()
            .filter_map(|a| {
                let start = parse_activity_epoch_sec(&a.start_iso)?;
                let dur = a.duration_sec.max(a.moving_duration_sec).max(0.0).round() as i64;
                Some((start, start + dur))
            })
            .collect()
    }

    pub fn is_post_run_dehydrated(weigh_in_epoch: i64, windows: &[(i64, i64)]) -> bool {
        windows
            .iter()
            .any(|&(_start, end)| weigh_in_epoch >= end - 5 * 60 && weigh_in_epoch <= end + 90 * 60)
    }

    /// Returns the newest morning / pre-run Garmin Scale entry, never updating from dehydrated post-run weigh-ins.
    pub fn latest_baseline_weigh_in<'a>(
        weigh_ins: &'a [WeightEntry],
        windows: &[(i64, i64)],
    ) -> Option<&'a WeightEntry> {
        weigh_ins
            .iter()
            .filter(|w| w.weight_kg > 0.0 && !is_post_run_dehydrated(w.timestamp_epoch_sec, windows))
            .max_by_key(|w| w.timestamp_epoch_sec)
    }

    /// Returns the newest morning / pre-run Garmin Scale weight, never updating from dehydrated post-run weigh-ins.
    pub fn latest_baseline_weight_kg(
        weigh_ins: &[WeightEntry],
        windows: &[(i64, i64)],
    ) -> Option<f64> {
        latest_baseline_weigh_in(weigh_ins, windows).map(|w| w.weight_kg)
    }

    pub fn pair_scale_weigh_ins(
        activity_start_epoch: i64,
        activity_end_epoch: i64,
        duration_sec: f64,
        weigh_ins: &[WeightEntry],
        existing: PostRunContext,
    ) -> PostRunContext {
        let mut ctx = existing;
        let pre_lo = activity_start_epoch - 45 * 60;
        let pre_hi = activity_start_epoch + 5 * 60;
        let post_lo = activity_end_epoch - 5 * 60;
        let post_hi = activity_end_epoch + 30 * 60;

        let scale_entries: Vec<&WeightEntry> = weigh_ins
            .iter()
            .filter(|w| {
                w.source == "garmin_scale"
                    && w.weight_kg > 0.0
                    && !is_midnight_placeholder(w.timestamp_epoch_sec)
            })
            .collect();

        let pre_match = scale_entries
            .iter()
            .copied()
            .filter(|w| w.timestamp_epoch_sec >= pre_lo && w.timestamp_epoch_sec <= pre_hi)
            .min_by_key(|w| (w.timestamp_epoch_sec - activity_start_epoch).abs());

        let post_match = scale_entries
            .iter()
            .copied()
            .filter(|w| {
                w.timestamp_epoch_sec >= post_lo
                    && w.timestamp_epoch_sec <= post_hi
                    && pre_match.map_or(true, |pre| w.timestamp_epoch_sec > pre.timestamp_epoch_sec)
            })
            .min_by_key(|w| (w.timestamp_epoch_sec - activity_end_epoch).abs());

        if !ctx.pre_weight_manually_edited && !ctx.post_weight_manually_edited {
            if let (Some(pre), Some(post)) = (pre_match, post_match) {
                if post.timestamp_epoch_sec > pre.timestamp_epoch_sec {
                    ctx.pre_run_weight_kg = Some(pre.weight_kg);
                    ctx.post_run_weight_kg = Some(post.weight_kg);
                    ctx.pre_weigh_in_offset_min = Some(
                        ((pre.timestamp_epoch_sec - activity_start_epoch) as f64 / 60.0).round() as i32,
                    );
                    ctx.post_weigh_in_offset_min = Some(
                        ((post.timestamp_epoch_sec - activity_end_epoch) as f64 / 60.0).round() as i32,
                    );
                    ctx.weight_source = Some("garmin_scale".to_string());
                    return ctx.with_computed_sweat(duration_sec);
                }
            }
            ctx.pre_run_weight_kg = None;
            ctx.post_run_weight_kg = None;
            ctx.pre_weigh_in_offset_min = None;
            ctx.post_weigh_in_offset_min = None;
            if ctx.weight_source.as_deref() == Some("garmin_scale") {
                ctx.weight_source = None;
            }
        } else {
            if !ctx.pre_weight_manually_edited {
                if let Some(pre) = pre_match {
                    ctx.pre_run_weight_kg = Some(pre.weight_kg);
                    ctx.pre_weigh_in_offset_min = Some(
                        ((pre.timestamp_epoch_sec - activity_start_epoch) as f64 / 60.0).round() as i32,
                    );
                    ctx.weight_source = Some("garmin_scale".to_string());
                } else {
                    ctx.pre_run_weight_kg = None;
                    ctx.pre_weigh_in_offset_min = None;
                    if ctx.weight_source.as_deref() == Some("garmin_scale") {
                        ctx.weight_source = None;
                    }
                }
            } else {
                ctx.pre_weigh_in_offset_min = None;
            }

            if !ctx.post_weight_manually_edited {
                if let Some(post) = post_match {
                    ctx.post_run_weight_kg = Some(post.weight_kg);
                    ctx.post_weigh_in_offset_min = Some(
                        ((post.timestamp_epoch_sec - activity_end_epoch) as f64 / 60.0).round() as i32,
                    );
                    if ctx.weight_source.is_none() {
                        ctx.weight_source = Some("garmin_scale".to_string());
                    }
                } else {
                    ctx.post_run_weight_kg = None;
                    ctx.post_weigh_in_offset_min = None;
                }
            } else {
                ctx.post_weigh_in_offset_min = None;
            }
        }

        ctx.with_computed_sweat(duration_sec)
    }

    pub fn pair_scale_weigh_ins_for_activity(
        type_key: &str,
        activity_start_epoch: i64,
        activity_end_epoch: i64,
        duration_sec: f64,
        weigh_ins: &[WeightEntry],
        existing: PostRunContext,
    ) -> PostRunContext {
        if is_water_sport(type_key) {
            let mut ctx = existing.without_sweat_metrics();
            ctx.pre_weight_manually_edited = false;
            ctx.post_weight_manually_edited = false;
            return ctx;
        }
        pair_scale_weigh_ins(
            activity_start_epoch,
            activity_end_epoch,
            duration_sec,
            weigh_ins,
            existing,
        )
    }

    pub fn resolve_effective_weight(
        post_run: Option<&PostRunContext>,
        ref_epoch: i64,
        weigh_ins: &[WeightEntry],
        windows: &[(i64, i64)],
        profile_weight_kg: Option<f64>,
    ) -> Option<ResolvedWeight> {
        if let Some(ctx) = post_run {
            if let Some(pre) = ctx.pre_run_weight_kg.filter(|&w| w > 0.0) {
                let source = if ctx.pre_weight_manually_edited {
                    "manual".to_string()
                } else {
                    ctx.weight_source.clone().unwrap_or_else(|| "manual".to_string())
                };
                return Some(ResolvedWeight {
                    weight_kg: pre,
                    source,
                    is_provisional: false,
                });
            }
        }
        let cutoff = ref_epoch - 14 * 86_400;
        if let Some(recent) = weigh_ins
            .iter()
            .filter(|w| {
                w.weight_kg > 0.0
                    && w.timestamp_epoch_sec >= cutoff
                    && w.timestamp_epoch_sec <= ref_epoch
                    && !is_post_run_dehydrated(w.timestamp_epoch_sec, windows)
            })
            .max_by_key(|w| w.timestamp_epoch_sec)
        {
            return Some(ResolvedWeight {
                weight_kg: recent.weight_kg,
                source: "latest_14d_weigh_in".to_string(),
                is_provisional: true,
            });
        }
        if let Some(base) = profile_weight_kg.filter(|&w| w > 0.0) {
            return Some(ResolvedWeight {
                weight_kg: base,
                source: "profile_baseline".to_string(),
                is_provisional: true,
            });
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivityRecord {
    pub garmin_id: i64,
    pub name: String,
    pub type_key: String,
    pub start_iso: String,
    pub distance_m: f64,
    pub duration_sec: f64,
    pub moving_duration_sec: f64,
    pub elevation_gain_m: f64,
    pub average_hr: Option<f64>,
    pub max_hr: Option<f64>,
    pub cadence_spm: Option<f64>,
    pub training_load: Option<f64>,
    #[serde(default)]
    pub average_power_w: Option<f64>,
    pub shoe_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gear_uuid: Option<String>,
    #[serde(default)]
    pub is_hyrox: Option<bool>,
    #[serde(default)]
    pub post_run_context: Option<PostRunContext>,
    #[serde(default)]
    pub fit_temp_source: Option<String>,
    #[serde(default)]
    pub garmin_notes: Option<String>,
    #[serde(default)]
    pub is_pr: Option<bool>,
    #[serde(default)]
    pub start_latitude: Option<f64>,
    #[serde(default)]
    pub start_longitude: Option<f64>,
}

impl ActivityRecord {
    pub fn distance_km(&self) -> f64 {
        self.distance_m / 1000.0
    }

    pub fn normalized_notes(&self) -> Option<&str> {
        self.garmin_notes
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BodyBatteryPoint {
    pub timestamp_ms: i64,
    pub level: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DayRecord {
    pub date: String,
    pub resting_hr: Option<i32>,
    pub stress_avg: Option<i32>,
    pub body_battery_high: Option<i32>,
    pub body_battery_latest: Option<i32>,
    #[serde(default)]
    pub body_battery_low: Option<i32>,
    #[serde(default)]
    pub body_battery_charged: Option<i32>,
    #[serde(default)]
    pub body_battery_drained: Option<i32>,
    #[serde(default)]
    pub body_battery_series: Option<Vec<BodyBatteryPoint>>,
    pub steps: Option<i32>,
    pub step_goal: Option<i32>,
    pub sleep_seconds: Option<i32>,
    #[serde(default)]
    pub sleep_duration_sec: Option<i32>,
    pub sleep_score: Option<i32>,
    #[serde(default)]
    pub sleep_start: Option<String>,
    #[serde(default)]
    pub sleep_end: Option<String>,
    #[serde(default)]
    pub sleep_deep_sec: Option<i32>,
    #[serde(default)]
    pub sleep_light_sec: Option<i32>,
    #[serde(default)]
    pub sleep_rem_sec: Option<i32>,
    #[serde(default)]
    pub sleep_awake_sec: Option<i32>,
    pub hrv_last_night: Option<i32>,
    pub hrv_status: Option<String>,
    #[serde(default)]
    pub hrv_weekly_avg: Option<i32>,
    #[serde(default)]
    pub hrv_baseline_low: Option<i32>,
    #[serde(default)]
    pub hrv_baseline_high: Option<i32>,
    #[serde(default)]
    pub sleep_need_minutes: Option<i32>,
    #[serde(default)]
    pub sleep_baseline_minutes: Option<i32>,
    #[serde(default)]
    pub sleep_awake_count: Option<i32>,
    #[serde(default)]
    pub sleep_avg_hr: Option<f64>,
    #[serde(default)]
    pub sleep_stress: Option<f64>,
    #[serde(default)]
    pub sleep_respiration_avg: Option<f64>,
    #[serde(default)]
    pub sleep_respiration_low: Option<f64>,
    #[serde(default)]
    pub sleep_respiration_high: Option<f64>,
    #[serde(default)]
    pub sleep_quality: Option<String>,
    #[serde(default)]
    pub hrv_last_night_5min_high: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DailyBriefingRecord {
    pub date: String,
    pub headline: String,
    pub body: String,
    pub action_cue: String,
    pub model_id: String,
    pub thinking_level: String,
    pub had_sleep: bool,
    pub generated_at: String,
    #[serde(default)]
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoachUsageEntry {
    pub timestamp: String,
    pub profile: String,
    pub model: String,
    pub prompt_tokens: i32,
    pub candidates_tokens: i32,
    pub thoughts_tokens: i32,
    pub total_tokens: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<i32>,
    pub finish_reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoachChatTurn {
    pub role: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineAudioAttachment {
    pub mime_type: String,
    pub data_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_sec: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StoredChatMessage {
    pub role: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_text: Option<String>,
    #[serde(default)]
    pub hidden_in_ui: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_id: Option<String>,
    #[serde(default)]
    pub is_stage3_audit: bool,
    #[serde(default)]
    pub proposals: Vec<CoachUpdateProposal>,
    #[serde(default, rename = "calendar_action_proposals", alias = "calendarActionProposals")]
    pub calendar_action_proposals: Vec<CalendarActionProposal>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CoachTurnResult {
    pub text: String,
    pub proposals: Vec<CoachUpdateProposal>,
    #[serde(default)]
    pub calendar_action_proposals: Vec<CalendarActionProposal>,
    #[serde(default)]
    pub post_run_context_updated: bool,
    pub last_turn_prompt_tokens: i32,
    pub last_turn_cached_tokens: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvailabilityEntry {
    pub key: String,
    pub value: String,
    pub valid_from: String,
    pub valid_until: String,
    pub source: String,
    pub last_confirmed: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CoachProfileThresholds {
    #[serde(default)]
    pub vt1_bpm: Option<i32>,
    #[serde(default)]
    pub vt2_bpm: Option<i32>,
    #[serde(default)]
    pub vt1_pace_sec_per_km: Option<i32>,
    #[serde(default)]
    pub vt2_pace_sec_per_km: Option<i32>,
    #[serde(default)]
    pub lthr_bpm: Option<i32>,
    #[serde(default)]
    pub max_hr_bpm: Option<i32>,
    #[serde(default)]
    pub resting_hr_bpm: Option<i32>,
    #[serde(default)]
    pub z2_range_bpm: Option<[i32; 2]>,
    #[serde(default)]
    pub z3_range_bpm: Option<[i32; 2]>,
    #[serde(default)]
    pub weight_kg: Option<f64>,
    #[serde(default)]
    pub primary_distance: Option<String>,
    #[serde(default)]
    pub hr_first_governor: Option<bool>,
    #[serde(default)]
    pub hard_pace_floor_sec_per_km: Option<i32>,
    #[serde(default)]
    pub hyrox_division: Option<String>,
    #[serde(default)]
    pub hyrox_watch_logging_mode: Option<String>,
    #[serde(default)]
    pub hyrox_target_total_time_sec: Option<i32>,
    #[serde(default)]
    pub hyrox_fresh_1km_pace_sec: Option<i32>,
    #[serde(default)]
    pub hyrox_compromised_1km_target_sec: Option<i32>,
    #[serde(default)]
    pub hyrox_weak_stations: Option<Vec<String>>,
}

impl CoachProfileThresholds {
    pub fn is_empty(&self) -> bool {
        self.vt1_bpm.is_none()
            && self.vt2_bpm.is_none()
            && self.vt1_pace_sec_per_km.is_none()
            && self.vt2_pace_sec_per_km.is_none()
            && self.lthr_bpm.is_none()
            && self.max_hr_bpm.is_none()
            && self.resting_hr_bpm.is_none()
            && self.z2_range_bpm.is_none()
            && self.z3_range_bpm.is_none()
            && self.weight_kg.is_none()
            && self.primary_distance.is_none()
            && self.hr_first_governor.is_none()
            && self.hard_pace_floor_sec_per_km.is_none()
            && self.hyrox_division.is_none()
            && self.hyrox_watch_logging_mode.is_none()
            && self.hyrox_target_total_time_sec.is_none()
            && self.hyrox_fresh_1km_pace_sec.is_none()
            && self.hyrox_compromised_1km_target_sec.is_none()
            && self.hyrox_weak_stations.is_none()
    }

    pub fn merged(&self, fallback: &Self) -> Self {
        Self {
            vt1_bpm: self.vt1_bpm.or(fallback.vt1_bpm),
            vt2_bpm: self.vt2_bpm.or(fallback.vt2_bpm),
            vt1_pace_sec_per_km: self.vt1_pace_sec_per_km.or(fallback.vt1_pace_sec_per_km),
            vt2_pace_sec_per_km: self.vt2_pace_sec_per_km.or(fallback.vt2_pace_sec_per_km),
            lthr_bpm: self.lthr_bpm.or(fallback.lthr_bpm),
            max_hr_bpm: self.max_hr_bpm.or(fallback.max_hr_bpm),
            resting_hr_bpm: self.resting_hr_bpm.or(fallback.resting_hr_bpm),
            z2_range_bpm: self.z2_range_bpm.or(fallback.z2_range_bpm),
            z3_range_bpm: self.z3_range_bpm.or(fallback.z3_range_bpm),
            weight_kg: self.weight_kg.or(fallback.weight_kg),
            primary_distance: self.primary_distance.clone().or_else(|| fallback.primary_distance.clone()),
            hr_first_governor: self.hr_first_governor.or(fallback.hr_first_governor),
            hard_pace_floor_sec_per_km: self.hard_pace_floor_sec_per_km.or(fallback.hard_pace_floor_sec_per_km),
            hyrox_division: self.hyrox_division.clone().or_else(|| fallback.hyrox_division.clone()),
            hyrox_watch_logging_mode: self.hyrox_watch_logging_mode.clone().or_else(|| fallback.hyrox_watch_logging_mode.clone()),
            hyrox_target_total_time_sec: self.hyrox_target_total_time_sec.or(fallback.hyrox_target_total_time_sec),
            hyrox_fresh_1km_pace_sec: self.hyrox_fresh_1km_pace_sec.or(fallback.hyrox_fresh_1km_pace_sec),
            hyrox_compromised_1km_target_sec: self.hyrox_compromised_1km_target_sec.or(fallback.hyrox_compromised_1km_target_sec),
            hyrox_weak_stations: self.hyrox_weak_stations.clone().or_else(|| fallback.hyrox_weak_stations.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CoachUpdateProposal {
    pub id: String,
    pub target_file: String,
    pub reason: String,
    pub updated_section_markdown: String,
    pub expires_on: Option<String>,
    pub diff_preview: String,
    pub status: String,
    #[serde(default)]
    pub plan_json: Option<PlanFile>,
    #[serde(default)]
    pub profile_thresholds: Option<CoachProfileThresholds>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CalendarActionOp {
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, rename = "type", alias = "session_type", skip_serializing_if = "Option::is_none")]
    pub session_type: Option<RunTypology>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_distance_km: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_duration_min: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hr_cap_bpm: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shoe_constraints: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpe_cap: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
}

impl CalendarActionOp {
    fn format_range(values: Option<&[f64]>, unit: &str, decimals: usize) -> Option<String> {
        let vals = values?;
        if vals.is_empty() {
            return None;
        }
        let formatted: Vec<String> = vals
            .iter()
            .map(|v| {
                if decimals == 0 {
                    format!("{}", v.round() as i64)
                } else {
                    format!("{v:.decimals$}")
                }
            })
            .collect();
        if formatted.len() == 2 && formatted[0] != formatted[1] {
            Some(format!("{}–{} {unit}", formatted[0], formatted[1]))
        } else {
            Some(format!("{} {unit}", formatted[0]))
        }
    }

    pub fn display_summary(&self, plan: Option<&PlanFile>) -> String {
        let existing: Option<&PlanSession> = plan.and_then(|p| {
            if let Some(sid) = self.session_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(m) = p.sessions.iter().find(|s| s.id == sid) {
                    return Some(m);
                }
            }
            if let Some(d) = self.date.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                return p.sessions.iter().find(|s| s.date == d);
            }
            None
        });

        let resolved_name = self
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| existing.map(|s| s.resolved_title()))
            .or_else(|| self.session_type.as_ref().map(|t| t.display_name().to_string()))
            .or_else(|| self.session_id.clone())
            .unwrap_or_else(|| "Session".to_string());

        let base_name = existing.map(|s| s.resolved_title()).unwrap_or_else(|| resolved_name.clone());

        match self.action.trim().to_ascii_lowercase().as_str() {
            "reschedule" => {
                let old_date = existing
                    .map(|s| s.date.as_str())
                    .or(self.date.as_deref())
                    .unwrap_or("?");
                let target_date = self
                    .new_date
                    .as_deref()
                    .or(self.date.as_deref())
                    .unwrap_or("?");
                let mut extras = Vec::new();
                if let Some(dist) = Self::format_range(self.target_distance_km.as_deref(), "km", 1) {
                    extras.push(dist);
                }
                if let Some(dur) = Self::format_range(self.target_duration_min.as_deref(), "min", 0) {
                    extras.push(dur);
                }
                if let Some(hr) = self.hr_cap_bpm {
                    extras.push(format!("HR <= {hr} bpm"));
                }
                let suffix = if extras.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", extras.join(", "))
                };
                format!("Move: {base_name} ({old_date} → {target_date}){suffix}")
            }
            "edit" => {
                let mut changes = Vec::new();
                if let Some(t) = self.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if existing.map(|e| e.resolved_title()) != Some(t.to_string()) {
                        let before = existing.map(|e| e.resolved_title()).unwrap_or_else(|| "title".to_string());
                        changes.push(format!("{before} → {t}"));
                    }
                }
                if let Some(ref next_type) = self.session_type {
                    if existing.map(|e| &e.session_type) != Some(next_type) {
                        let before = existing
                            .map(|e| e.session_type.display_name())
                            .unwrap_or("type");
                        changes.push(format!("{before} → {}", next_type.display_name()));
                    }
                }
                if let Some(ref next_dist) = self.target_distance_km {
                    let before = Self::format_range(existing.map(|e| e.target.distance_km.as_slice()), "km", 1)
                        .unwrap_or_else(|| "—".to_string());
                    let after = Self::format_range(Some(next_dist.as_slice()), "km", 1)
                        .unwrap_or_else(|| "—".to_string());
                    changes.push(format!("{before} → {after}"));
                }
                if let Some(ref next_dur) = self.target_duration_min {
                    let before = Self::format_range(existing.map(|e| e.target.duration_min.as_slice()), "min", 0)
                        .unwrap_or_else(|| "—".to_string());
                    let after = Self::format_range(Some(next_dur.as_slice()), "min", 0)
                        .unwrap_or_else(|| "—".to_string());
                    changes.push(format!("{before} → {after}"));
                }
                if let Some(hr) = self.hr_cap_bpm {
                    if existing.map(|e| e.hr_cap_bpm) != Some(hr) {
                        let before = existing
                            .map(|e| format!("HR <= {}", e.hr_cap_bpm))
                            .unwrap_or_else(|| "HR".to_string());
                        changes.push(format!("{before} → HR <= {hr} bpm"));
                    }
                }
                if let Some(nd) = self.new_date.as_deref().or(self.date.as_deref()) {
                    if let Some(ed) = existing.map(|e| e.date.as_str()) {
                        if nd != ed {
                            changes.push(format!("{ed} → {nd}"));
                        }
                    }
                }
                if changes.is_empty()
                    && self
                        .notes
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .is_some()
                {
                    changes.push("notes updated".to_string());
                }
                let detail = if changes.is_empty() {
                    "updated parameters".to_string()
                } else {
                    changes.join("; ")
                };
                let date_suffix = existing
                    .map(|e| e.date.as_str())
                    .or(self.date.as_deref())
                    .map(|d| format!(" ({d})"))
                    .unwrap_or_default();
                format!("Edit: {base_name}{date_suffix} · {detail}")
            }
            "skip" => {
                let d = existing
                    .map(|s| s.date.as_str())
                    .or(self.date.as_deref())
                    .unwrap_or("?");
                let reason_suffix = self
                    .skip_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|r| format!(" — {r}"))
                    .unwrap_or_default();
                format!("Skip: {d} · {base_name}{reason_suffix}")
            }
            "add" => {
                let d = self
                    .date
                    .as_deref()
                    .or(self.new_date.as_deref())
                    .unwrap_or("?");
                let mut parts = Vec::new();
                if let Some(dist) = Self::format_range(self.target_distance_km.as_deref(), "km", 1) {
                    parts.push(dist);
                }
                if let Some(dur) = Self::format_range(self.target_duration_min.as_deref(), "min", 0) {
                    parts.push(dur);
                }
                if let Some(hr) = self.hr_cap_bpm {
                    parts.push(format!("HR <= {hr} bpm"));
                }
                let detail = if parts.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", parts.join(", "))
                };
                format!("Add: {resolved_name} ({d}){detail}")
            }
            "remove" => {
                let d = existing
                    .map(|s| s.date.as_str())
                    .or(self.date.as_deref())
                    .unwrap_or("?");
                format!("Remove: {base_name} ({d})")
            }
            other => format!("{other}: {resolved_name}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CalendarActionProposal {
    pub id: String,
    pub summary: String,
    #[serde(default)]
    pub operations: Vec<CalendarActionOp>,
    #[serde(default)]
    pub base_plan_revision: Option<i32>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default)]
    pub operation_summaries: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitTrackPoint {
    pub timestamp_sec: f64,
    #[serde(default)]
    pub time_sec: f64,
    pub distance_m: f64,
    pub speed_mps: f64,
    pub pace_sec_per_km: Option<f64>,
    pub heart_rate_bpm: Option<f64>,
    pub cadence_spm: Option<f64>,
    pub altitude_m: Option<f64>,
    #[serde(default)]
    pub power_w: Option<f64>,
    #[serde(default)]
    pub gct_ms: Option<f64>,
    #[serde(default)]
    pub stance_time_pct: Option<f64>,
    #[serde(default)]
    pub vertical_oscillation_mm: Option<f64>,
    #[serde(default)]
    pub vertical_ratio_pct: Option<f64>,
    #[serde(default)]
    pub step_length_mm: Option<f64>,
    #[serde(default)]
    pub stance_balance_left_pct: Option<f64>,
    #[serde(default)]
    pub temperature_c: Option<f64>,
    #[serde(default)]
    pub respiration_brpm: Option<f64>,
    #[serde(default)]
    pub latitude_deg: Option<f64>,
    #[serde(default)]
    pub longitude_deg: Option<f64>,
    #[serde(default)]
    pub impact_load: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitSplit {
    pub km_index: i32,
    pub distance_m: f64,
    pub duration_sec: f64,
    pub pace_sec_per_km: Option<f64>,
    pub avg_hr_bpm: Option<f64>,
    pub avg_cadence_spm: Option<f64>,
    pub elevation_gain_m: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitGuardrailAudit {
    pub pace_floor_sec_per_km: Option<i32>,
    pub easy_hr_ceiling_bpm: Option<i32>,
    pub pace_floor_violations: i32,
    pub hr_ceiling_violations: i32,
    pub compliant: bool,
    #[serde(default)]
    pub is_trail_or_hilly: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vert_m_per_km: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace_floor_exempt_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct FitLap {
    pub elapsed_sec: f64,
    pub moving_sec: f64,
    pub distance_m: f64,
    pub avg_hr_bpm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_hr_bpm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_power_w: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_cadence: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_strokes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swim_stroke: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_active_lengths: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace_sec_per_100m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swolf: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SwimLength {
    pub length_index: usize,
    pub start_time_sec: f64,
    pub elapsed_sec: f64,
    pub timer_sec: f64,
    pub is_active: bool,
    pub distance_m: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strokes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_cadence_spm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace_sec_per_100m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swolf: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_hr_bpm: Option<f64>,
    #[serde(default)]
    pub is_outlier: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SwimSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_length_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_length_unit: Option<String>,
    pub total_lengths: usize,
    pub active_lengths: usize,
    pub rest_lengths: usize,
    pub active_distance_m: f64,
    pub active_time_sec: f64,
    pub rest_time_sec: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_pace_sec_per_100m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_pace_sec_per_100m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub best_pace_sec_per_100m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_half_pace_sec_per_100m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_half_pace_sec_per_100m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace_drift_sec_per_100m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_swolf: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_swolf: Option<f64>,
    #[serde(default)]
    pub outlier_lengths: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_strokes_per_length: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_stroke_rate_spm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_stroke: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_hr_bpm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_hr_bpm: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompromisedRunAudit {
    pub run_segment_count: usize,
    pub first_half_avg_pace_sec_per_km: f64,
    pub second_half_avg_pace_sec_per_km: f64,
    pub pace_fade_sec_per_km: f64,
    pub first_half_avg_hr: Option<f64>,
    pub second_half_avg_hr: Option<f64>,
    pub hr_drift_bpm: Option<f64>,
}

impl CompromisedRunAudit {
    pub fn compute(laps: &[FitLap]) -> Option<Self> {
        struct Seg {
            is_run: bool,
            distance: f64,
            seconds: f64,
            avg_hr: Option<f64>,
        }
        let segments: Vec<Seg> = laps
            .iter()
            .filter_map(|lap| {
                let sec = if lap.moving_sec > 0.0 { lap.moving_sec } else { lap.elapsed_sec };
                if sec <= 0.0 {
                    return None;
                }
                let pace = if lap.distance_m > 0.0 {
                    sec / (lap.distance_m / 1000.0)
                } else {
                    f64::INFINITY
                };
                let is_run = lap.distance_m >= 600.0 && pace <= 600.0;
                Some(Seg {
                    is_run,
                    distance: lap.distance_m,
                    seconds: sec,
                    avg_hr: lap.avg_hr_bpm,
                })
            })
            .collect();
        if segments.len() < 4 {
            return None;
        }
        let runs: Vec<&Seg> = segments.iter().filter(|s| s.is_run).collect();
        let stations = segments.len() - runs.len();
        if runs.len() < 2 || stations < 2 {
            return None;
        }
        let mut transitions = 0usize;
        for i in 1..segments.len() {
            if segments[i].is_run != segments[i - 1].is_run {
                transitions += 1;
            }
        }
        if transitions < 3 {
            return None;
        }
        let mid = runs.len() / 2;
        let first = &runs[..mid];
        let second = &runs[mid..];

        let calc_pace = |segs: &[&Seg]| -> f64 {
            let meters: f64 = segs.iter().map(|s| s.distance).sum();
            let secs: f64 = segs.iter().map(|s| s.seconds).sum();
            if meters > 0.0 { secs / (meters / 1000.0) } else { 0.0 }
        };
        let calc_hr = |segs: &[&Seg]| -> Option<f64> {
            let vals: Vec<f64> = segs.iter().filter_map(|s| s.avg_hr).collect();
            if vals.is_empty() { None } else { Some(vals.iter().sum::<f64>() / vals.len() as f64) }
        };
        let r1 = |v: f64| (v * 10.0).round() / 10.0;

        let first_pace = r1(calc_pace(first));
        let second_pace = r1(calc_pace(second));
        let first_hr = calc_hr(first).map(r1);
        let second_hr = calc_hr(second).map(r1);
        let drift = match (first_hr, second_hr) {
            (Some(a), Some(b)) => Some(r1(b - a)),
            _ => None,
        };

        Some(Self {
            run_segment_count: runs.len(),
            first_half_avg_pace_sec_per_km: first_pace,
            second_half_avg_pace_sec_per_km: second_pace,
            pace_fade_sec_per_km: r1(second_pace - first_pace),
            first_half_avg_hr: first_hr,
            second_half_avg_hr: second_hr,
            hr_drift_bpm: drift,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AthleteType {
    #[default]
    Runner,
    Hyrox,
    HybridBoth,
}

impl AthleteType {
    pub fn as_str(&self) -> &'static str {
        match self {
            AthleteType::Runner => "runner",
            AthleteType::Hyrox => "hyrox",
            AthleteType::HybridBoth => "hybrid_both",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "hyrox" => AthleteType::Hyrox,
            "hybrid_both" => AthleteType::HybridBoth,
            _ => AthleteType::Runner,
        }
    }

    pub fn to_training_discipline(&self) -> TrainingDiscipline {
        match self {
            AthleteType::Runner => TrainingDiscipline::Running,
            AthleteType::Hyrox => TrainingDiscipline::Hyrox,
            AthleteType::HybridBoth => TrainingDiscipline::Hybrid,
        }
    }

    pub fn from_training_discipline(d: TrainingDiscipline) -> Self {
        match d {
            TrainingDiscipline::Running => AthleteType::Runner,
            TrainingDiscipline::Hyrox => AthleteType::Hyrox,
            TrainingDiscipline::Hybrid => AthleteType::HybridBoth,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RunnerConfig {
    pub primary_distance: Option<String>,
    #[serde(default)]
    pub hr_first_governor: bool,
    pub pace_floor_sec_per_km: Option<i32>,
    pub z2_range_bpm: Option<[i32; 2]>,
    pub z3_range_bpm: Option<[i32; 2]>,
    pub lthr_bpm: Option<i32>,
    #[serde(default)]
    pub vt1_bpm: Option<i32>,
    #[serde(default)]
    pub vt2_bpm: Option<i32>,
    #[serde(default)]
    pub vt1_pace_sec_per_km: Option<i32>,
    #[serde(default)]
    pub vt2_pace_sec_per_km: Option<i32>,
    #[serde(default)]
    pub max_hr_bpm: Option<i32>,
    #[serde(default)]
    pub resting_hr_bpm: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct HyroxConfig {
    pub division: Option<String>,
    pub watch_logging_mode: Option<String>,
    pub target_total_time_sec: Option<i32>,
    pub fresh_1km_pace_sec: Option<i32>,
    pub compromised_1km_target_sec: Option<i32>,
    #[serde(default)]
    pub weak_stations: Vec<String>,
}

impl HyroxConfig {
    pub fn official_weights_summary(&self) -> &'static str {
        match self.division.as_deref().unwrap_or("").to_lowercase().as_str() {
            d if d.contains("pro") && d.contains("women") => {
                "Pro Women: Sled Push 152 kg, Sled Pull 103 kg, Farmers Carry 2x24 kg, Sandbag Lunges 20 kg, Wall Balls 6 kg"
            }
            d if d.contains("pro") => {
                "Pro Men: Sled Push 202 kg, Sled Pull 153 kg, Farmers Carry 2x32 kg, Sandbag Lunges 30 kg, Wall Balls 9 kg"
            }
            d if d.contains("women") => {
                "Open Women: Sled Push 102 kg, Sled Pull 78 kg, Farmers Carry 2x16 kg, Sandbag Lunges 10 kg, Wall Balls 4 kg"
            }
            _ => {
                "Open Men / Doubles: Sled Push 152 kg, Sled Pull 103 kg, Farmers Carry 2x24 kg, Sandbag Lunges 20 kg, Wall Balls 6 kg"
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct UserProfile {
    pub athlete_type: AthleteType,
    pub onboarding_completed: bool,
    pub runner_config: RunnerConfig,
    pub hyrox_config: HyroxConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LapKind {
    Run,
    Station,
    Roxzone,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassifiedLap {
    pub lap_index: usize,
    pub kind: LapKind,
    pub elapsed_sec: f64,
    pub moving_sec: f64,
    pub distance_m: f64,
    pub pace_sec_per_km: Option<f64>,
    pub avg_hr_bpm: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HyroxDissection {
    pub is_hyrox_sim: bool,
    pub run_splits: Vec<ClassifiedLap>,
    pub station_splits: Vec<ClassifiedLap>,
    pub roxzone_transitions: Vec<ClassifiedLap>,
    pub clean_run_pace_sec_per_km: Option<f64>,
    pub clean_aerobic_efficiency: Option<f64>,
    pub compromised_pace_decay_sec: Option<f64>,
    pub station_hr_recovery_sec: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitTrackAnalysis {
    pub garmin_id: i64,
    pub chart_points: Vec<FitTrackPoint>,
    pub full_points: Vec<FitTrackPoint>,
    pub splits: Vec<FitSplit>,
    #[serde(default)]
    pub laps: Vec<FitLap>,
    #[serde(default)]
    pub compromised_run_audit: Option<CompromisedRunAudit>,
    #[serde(default)]
    pub hyrox_dissection: Option<HyroxDissection>,
    #[serde(default)]
    pub forensic_telemetry: Option<crate::forensic_extractor::ForensicTelemetryReport>,
    #[serde(default = "default_temp_source")]
    pub temp_source: String,
    pub decoupling_pct: Option<f64>,
    pub audit: FitGuardrailAudit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fit_sport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fit_sub_sport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swim_summary: Option<SwimSummary>,
    #[serde(default)]
    pub swim_lengths: Vec<SwimLength>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_calories: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aerobic_te: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anaerobic_te: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gear_uuid: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gear_uuids: Vec<String>,
    #[serde(default)]
    pub parser_version: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivityDetailPayload {
    pub activity: ActivityRecord,
    pub track: Option<FitTrackAnalysis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_fetch_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct FitBaselineProbe {
    pub scanned_files: usize,
    pub detected_max_hr: Option<i32>,
    pub detected_rhr_baseline: Option<i32>,
    pub estimated_lthr: Option<i32>,
    pub weekly_km_est: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NightHrvReading {
    pub timestamp_iso: String,
    pub timestamp_ms: i64,
    pub value_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct NightHrvDetail {
    pub date: String,
    pub readings: Vec<NightHrvReading>,
    pub last_night_avg: Option<i32>,
    pub last_night_5min_high: Option<i32>,
    pub baseline_low: Option<i32>,
    pub baseline_high: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DistanceRecordEntry {
    pub label: String,
    pub distance_m: f64,
    pub time_sec: f64,
    pub pace_sec_per_km: f64,
    pub date: String,
    pub activity_id: i64,
    pub activity_name: String,
    pub average_hr: Option<f64>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MilestoneRecordEntry {
    pub key: String,
    pub label: String,
    pub value_display: String,
    pub value_num: f64,
    pub date: String,
    pub activity_id: Option<i64>,
    pub activity_name: Option<String>,
    pub average_hr: Option<f64>,
    pub pace_sec_per_km: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RacePredictionEntry {
    pub label: String,
    pub distance_m: f64,
    pub predicted_sec: f64,
    pub pace_sec_per_km: f64,
    pub source_label: String,
    pub source_time_sec: f64,
    pub source_date: String,
    pub source_activity_id: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct YearlyDistanceBest {
    pub year: i32,
    pub bests: HashMap<String, DistanceRecordEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressionPoint {
    pub date: String,
    pub time_sec: f64,
    pub pace_sec_per_km: f64,
    pub activity_id: i64,
    pub activity_name: String,
    pub is_record_break: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DistanceProgressionSeries {
    pub label: String,
    pub distance_m: f64,
    pub total_runs: usize,
    pub broken_count: usize,
    pub points: Vec<ProgressionPoint>,
}

pub const HYROX_STATION_NAMES: [&str; 8] = [
    "1000m SkiErg",
    "50m Sled Push",
    "50m Sled Pull",
    "80m Burpee Broad Jumps",
    "1000m Row",
    "200m Farmers Carry",
    "100m Sandbag Lunges",
    "100 Wall Balls",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HyroxRecordEntry {
    pub activity_id: i64,
    pub activity_name: String,
    pub date: String,
    pub time_sec: f64,
    pub average_hr: Option<f64>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HyroxResilienceRecord {
    pub activity_id: i64,
    pub activity_name: String,
    pub date: String,
    pub decay_sec_per_km: f64,
    pub run_count: usize,
    pub average_hr: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HyroxStationRecord {
    pub station_index: usize,
    pub station_name: String,
    pub activity_id: i64,
    pub activity_name: String,
    pub date: String,
    pub time_sec: f64,
    pub average_hr: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct HyroxRecordsSummary {
    pub total_hyrox_sessions: usize,
    pub fastest_full_sim: Option<HyroxRecordEntry>,
    pub fastest_half_sim: Option<HyroxRecordEntry>,
    pub best_clean_1k_run: Option<HyroxRecordEntry>,
    pub best_compromised_resilience: Option<HyroxResilienceRecord>,
    #[serde(default)]
    pub best_station_splits: Vec<HyroxStationRecord>,
}

pub fn is_hyrox_discipline_enabled(profile: &UserProfile, config: &AthleteConfig) -> bool {
    if matches!(profile.athlete_type, AthleteType::Hyrox | AthleteType::HybridBoth) {
        return true;
    }
    if config.objective.goal_type == GoalType::HybridHyrox {
        return true;
    }
    matches!(
        config.discipline,
        Some(TrainingDiscipline::Hyrox | TrainingDiscipline::Hybrid)
    )
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RecordsPayload {
    pub distance_records: Vec<DistanceRecordEntry>,
    pub milestones: Vec<MilestoneRecordEntry>,
    pub predictions: Vec<RacePredictionEntry>,
    pub prediction_window_months: i32,
    pub yearly_bests: Vec<YearlyDistanceBest>,
    #[serde(default)]
    pub progression: Vec<DistanceProgressionSeries>,
    pub pr_activities: Vec<ActivityRecord>,
    pub total_outdoor_runs: usize,
    pub scanned_fit_runs: usize,
    #[serde(default)]
    pub hyrox_records: HyroxRecordsSummary,
    #[serde(default)]
    pub newly_downloaded_fits: usize,
    #[serde(default)]
    pub prefetch_warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AnalyticsDatasetPayload {
    pub activities: Vec<ActivityRecord>,
    pub days: Vec<DayRecord>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CachedHealthTakes {
    pub sleep_take: Option<DailyBriefingRecord>,
    pub hrv_take: Option<DailyBriefingRecord>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ExplorerTally {
    pub count: usize,
    pub distance_m: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExplorerCountryVisit {
    pub id: String,
    pub iso: String,
    pub name: String,
    pub continent: String,
    pub flag: String,
    pub label_lat: f64,
    pub label_lon: f64,
    pub first_iso: String,
    pub last_iso: String,
    pub count: usize,
    pub distance_m: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExplorerCityVisit {
    pub city_id: usize,
    pub name: String,
    pub country_id: String,
    pub country_iso: String,
    pub country_name: String,
    pub flag: String,
    pub lat: f64,
    pub lon: f64,
    pub first_iso: String,
    pub count: usize,
    pub distance_m: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExplorerLeg {
    pub from_country_id: String,
    pub from_lat: f64,
    pub from_lon: f64,
    pub to_country_id: String,
    pub to_lat: f64,
    pub to_lon: f64,
    pub date_iso: String,
    pub year: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExplorerYearSummary {
    pub year: i32,
    pub country_ids: Vec<String>,
    pub new_country_ids: Vec<String>,
    pub city_ids: Vec<usize>,
    pub new_cities: usize,
    pub country_tallies: HashMap<String, ExplorerTally>,
    pub city_tallies: HashMap<usize, ExplorerTally>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExplorerFirstVisit {
    pub country_id: String,
    pub iso: String,
    pub name: String,
    pub flag: String,
    pub first_iso: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ExplorerSummaryPayload {
    pub sport_filter: String,
    pub visits: Vec<ExplorerCountryVisit>,
    pub cities: Vec<ExplorerCityVisit>,
    pub legs: Vec<ExplorerLeg>,
    pub years: Vec<ExplorerYearSummary>,
    pub continents: Vec<String>,
    pub first_visit: Option<ExplorerFirstVisit>,
    pub total_located_activities: usize,
    pub total_activities_in_filter: usize,
}
