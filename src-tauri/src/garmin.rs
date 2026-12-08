use crate::models::{
    classify_sport_family, default_temp_source, ActivityRecord, AthleteConfig, BodyBatteryPoint,
    ClassifiedLap, CompromisedRunAudit, DayRecord, FitBaselineProbe, FitGuardrailAudit, FitLap,
    FitSplit, FitTrackAnalysis, FitTrackPoint, GearEligibility, GearGarminMeta, GearInventoryFile,
    GearItem, HyroxDissection, LapKind, NightHrvDetail, NightHrvReading, SportFamily, SwimLength,
    SwimSummary, WeightEntry, APP_SERVICE, GARMIN_ACCOUNT, GARMIN_KEYRING_SERVICE,
};
use crate::storage::{CredentialStore, Database, SharedStore};
use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime, Utc};
use reqwest::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::sync::OnceLock;
use std::time::{Duration as StdDuration, Instant};
use thiserror::Error;
use tokio::sync::Mutex;

pub const WELLNESS_CHUNK_DAYS: i64 = 28;

pub const GARMIN_API_BASE: &str = "https://personal.connectapi.garmin.com";
const TOKEN_PATH: &str = "/personalapitoken-service/personal-api/personal-api-key/token";
const TOKEN_LIFETIME_SECS: i64 = 23 * 3600;
const REQUEST_GAP_MS: u64 = 350;

#[derive(Debug, Error)]
pub enum GarminError {
    #[error("Add your Personal API key first.")]
    NoKey,
    #[error("The key wasn't accepted. It may have expired or been deleted.")]
    BadKey,
    #[error("Rate limited by Garmin. Try again in a few minutes.")]
    RateLimited,
    #[error("HTTP error {0}: {1}")]
    Http(u16, String),
    #[error("Network error: {0}")]
    Network(#[from] reqwest::Error),
    #[error("JSON decode error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("ZIP unpack error: {0}")]
    Zip(String),
}

#[derive(Clone)]
struct TokenState {
    value: String,
    expires_at: chrono::DateTime<Utc>,
}

static SHARED_GARMIN_TOKEN: OnceLock<std::sync::Mutex<Option<(String, TokenState)>>> =
    OnceLock::new();

pub fn sanitize_http_error_body(status: u16, body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.starts_with('<') {
        format!("Garmin server temporarily unavailable (HTTP {status})")
    } else if trimmed.is_empty() {
        format!("HTTP {status}")
    } else {
        trimmed.chars().take(200).collect()
    }
}

pub fn normalize_gear_uuid(raw: &str) -> String {
    let cleaned = raw.trim().trim_matches('\0').trim();
    if cleaned.is_empty() {
        return String::new();
    }
    let lower = cleaned.to_ascii_lowercase();
    if matches!(lower.as_str(), "none" | "null" | "unknown") {
        return String::new();
    }
    lower.replace('-', "")
}

pub fn format_gear_uuid(raw: &str) -> String {
    let norm = normalize_gear_uuid(raw);
    if norm.is_empty() {
        return String::new();
    }
    if norm.len() == 32 && norm.bytes().all(|b| b.is_ascii_hexdigit()) {
        format!(
            "{}-{}-{}-{}-{}",
            &norm[0..8],
            &norm[8..12],
            &norm[12..16],
            &norm[16..20],
            &norm[20..32]
        )
    } else {
        raw.trim().trim_matches('\0').trim().to_string()
    }
}

fn extract_gear_uuid_from_fit_value(val: &fitparser::Value) -> Option<String> {
    match val {
        fitparser::Value::String(s) => {
            let formatted = format_gear_uuid(s);
            if normalize_gear_uuid(&formatted).is_empty() {
                None
            } else {
                Some(formatted)
            }
        }
        fitparser::Value::Array(items) => {
            let mut bytes = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    fitparser::Value::Byte(b)
                    | fitparser::Value::UInt8(b)
                    | fitparser::Value::UInt8z(b)
                    | fitparser::Value::Enum(b) => bytes.push(*b),
                    fitparser::Value::SInt8(b) => bytes.push(*b as u8),
                    _ => {}
                }
            }
            if bytes.is_empty() {
                return None;
            }
            // If 16-byte raw UUID and not all-zero or all-0xFF (FIT invalid sentinel)
            // Also check if it's a 16-byte ASCII prefix vs binary: 16 bytes cannot hold a 32-char hex string,
            // so 16 bytes with non-zero/non-0xFF data is always raw 128-bit UUID bytes.
            if bytes.len() == 16
                && bytes.iter().any(|&b| b != 0x00)
                && bytes.iter().any(|&b| b != 0xFF)
            {
                let mut hex = String::with_capacity(32);
                for b in &bytes {
                    use std::fmt::Write as _;
                    let _ = write!(hex, "{b:02x}");
                }
                let formatted = format_gear_uuid(&hex);
                return if normalize_gear_uuid(&formatted).is_empty() {
                    None
                } else {
                    Some(formatted)
                };
            }
            let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
            let text = std::str::from_utf8(&bytes[..end]).ok()?;
            let formatted = format_gear_uuid(text);
            if normalize_gear_uuid(&formatted).is_empty() {
                None
            } else {
                Some(formatted)
            }
        }
        _ => None,
    }
}

fn push_unique_gear_uuid(out: &mut Vec<String>, raw: &str) {
    let formatted = format_gear_uuid(raw);
    let norm = normalize_gear_uuid(&formatted);
    if !norm.is_empty() && !out.iter().any(|existing| normalize_gear_uuid(existing) == norm) {
        out.push(formatted);
    }
}

fn key_fingerprint(key: &str) -> String {
    let digest = Sha256::digest(key.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub struct GarminClient {
    http: Client,
    api_key: Option<String>,
    token: Mutex<Option<TokenState>>,
    last_request: Mutex<Option<Instant>>,
}

impl GarminClient {
    pub fn new(api_key_override: Option<String>) -> Self {
        Self {
            http: Client::new(),
            api_key: api_key_override,
            token: Mutex::new(None),
            last_request: Mutex::new(None),
        }
    }

    fn resolve_key(&self) -> Result<String, GarminError> {
        if let Some(ref k) = self.api_key {
            let trimmed = k.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_string());
            }
        }
        CredentialStore::read_secret(GARMIN_KEYRING_SERVICE, GARMIN_ACCOUNT)
            .or_else(|| CredentialStore::read_secret(APP_SERVICE, GARMIN_ACCOUNT))
            .ok_or(GarminError::NoKey)
    }

    async fn pace_gap(&self) {
        let mut guard = self.last_request.lock().await;
        if let Some(prev) = *guard {
            let elapsed = prev.elapsed();
            let min_gap = StdDuration::from_millis(REQUEST_GAP_MS);
            if elapsed < min_gap {
                tokio::time::sleep(min_gap - elapsed).await;
            }
        }
        *guard = Some(Instant::now());
    }

    pub async fn authenticate(&self, force: bool) -> Result<String, GarminError> {
        let key = self.resolve_key()?;
        let fingerprint = key_fingerprint(&key);
        let now = Utc::now();

        if !force {
            {
                let guard = self.token.lock().await;
                if let Some(ref st) = *guard {
                    if st.expires_at > now {
                        return Ok(st.value.clone());
                    }
                }
            }
            if let Ok(shared_guard) = SHARED_GARMIN_TOKEN
                .get_or_init(|| std::sync::Mutex::new(None))
                .lock()
            {
                if let Some((ref cached_fp, ref st)) = *shared_guard {
                    if cached_fp == &fingerprint && st.expires_at > now {
                        return Ok(st.value.clone());
                    }
                }
            }
        }

        let url = format!("{GARMIN_API_BASE}{TOKEN_PATH}");
        let mut token_val: Option<String> = None;
        for attempt in 0..3u64 {
            self.pace_gap().await;
            let resp = self
                .http
                .post(&url)
                .header("Authorization", format!("ApiKey {key}"))
                .send()
                .await?;

            let status = resp.status().as_u16();
            let body = resp.text().await?;
            if status == 200 {
                let mut val = body.trim().to_string();
                if val.starts_with('{') {
                    if let Ok(obj) = serde_json::from_str::<serde_json::Value>(&val) {
                        if let Some(t) = obj
                            .get("access_token")
                            .or_else(|| obj.get("accessToken"))
                            .or_else(|| obj.get("token"))
                            .and_then(|v| v.as_str())
                        {
                            val = t.to_string();
                        }
                    }
                }
                token_val = Some(val);
                break;
            }
            if status == 401 || status == 403 {
                return Err(GarminError::BadKey);
            }
            if status == 429 {
                if attempt + 1 >= 3 {
                    return Err(GarminError::RateLimited);
                }
                let backoff_secs = if attempt == 0 { 5 } else { 15 };
                tokio::time::sleep(StdDuration::from_secs(backoff_secs)).await;
                continue;
            }
            return Err(GarminError::Http(status, sanitize_http_error_body(status, &body)));
        }

        let token_val = token_val.ok_or(GarminError::RateLimited)?;
        let new_state = TokenState {
            value: token_val.clone(),
            expires_at: Utc::now() + Duration::seconds(TOKEN_LIFETIME_SECS),
        };
        if let Ok(mut shared_guard) = SHARED_GARMIN_TOKEN
            .get_or_init(|| std::sync::Mutex::new(None))
            .lock()
        {
            *shared_guard = Some((fingerprint, new_state.clone()));
        }
        let mut guard = self.token.lock().await;
        *guard = Some(new_state);
        Ok(token_val)
    }

    pub async fn get_bytes(&self, path: &str, query: &[(&str, &str)], accept: &str) -> Result<Vec<u8>, GarminError> {
        self.get_bytes_inner(path, query, accept, true).await
    }

    pub async fn get_bytes_with_timeout(
        &self,
        path: &str,
        query: &[(&str, &str)],
        accept: &str,
        timeout_secs: u64,
    ) -> Result<Vec<u8>, GarminError> {
        let bearer = self.authenticate(false).await?;
        self.pace_gap().await;
        let url = format!("{GARMIN_API_BASE}{path}");
        let resp = tokio::time::timeout(
            StdDuration::from_secs(timeout_secs.max(1)),
            self.http
                .get(&url)
                .query(query)
                .header("Authorization", format!("Bearer {bearer}"))
                .header("Accept", accept)
                .send(),
        )
        .await
        .map_err(|_| GarminError::Http(504, format!("Request timed out after {timeout_secs}s")))??;

        let status = resp.status().as_u16();
        match status {
            200 => Ok(resp.bytes().await?.to_vec()),
            204 => Ok(b"null".to_vec()),
            401 => {
                let fresh = self.authenticate(true).await?;
                self.pace_gap().await;
                let retry = tokio::time::timeout(
                    StdDuration::from_secs(timeout_secs.max(1)),
                    self.http
                        .get(&url)
                        .query(query)
                        .header("Authorization", format!("Bearer {fresh}"))
                        .header("Accept", accept)
                        .send(),
                )
                .await
                .map_err(|_| {
                    GarminError::Http(504, format!("Request timed out after {timeout_secs}s"))
                })??;
                let r_status = retry.status().as_u16();
                match r_status {
                    200 => Ok(retry.bytes().await?.to_vec()),
                    204 => Ok(b"null".to_vec()),
                    401 | 403 => Err(GarminError::BadKey),
                    429 => Err(GarminError::RateLimited),
                    code => {
                        let text = retry.text().await.unwrap_or_default();
                        Err(GarminError::Http(code, sanitize_http_error_body(code, &text)))
                    }
                }
            }
            403 => Err(GarminError::BadKey),
            429 => Err(GarminError::RateLimited),
            code => {
                let text = resp.text().await.unwrap_or_default();
                Err(GarminError::Http(code, sanitize_http_error_body(code, &text)))
            }
        }
    }

    async fn get_bytes_inner(
        &self,
        path: &str,
        query: &[(&str, &str)],
        accept: &str,
        retry_429: bool,
    ) -> Result<Vec<u8>, GarminError> {
        let mut renewed = false;
        let max_attempts = if retry_429 { 4u64 } else { 2u64 };
        for attempt in 0..max_attempts {
            let bearer = self.authenticate(false).await?;
            self.pace_gap().await;
            let url = format!("{GARMIN_API_BASE}{path}");
            let resp = self
                .http
                .get(&url)
                .query(query)
                .header("Authorization", format!("Bearer {bearer}"))
                .header("Accept", accept)
                .send()
                .await?;

            let status = resp.status().as_u16();
            match status {
                200 => return Ok(resp.bytes().await?.to_vec()),
                204 => return Ok(b"null".to_vec()),
                401 if !renewed => {
                    renewed = true;
                    let _ = self.authenticate(true).await?;
                }
                401 | 403 => return Err(GarminError::BadKey),
                429 => {
                    if !retry_429 || attempt + 1 >= max_attempts {
                        return Err(GarminError::RateLimited);
                    }
                    tokio::time::sleep(StdDuration::from_secs(15 * (attempt + 1))).await;
                }
                code => {
                    let text = resp.text().await.unwrap_or_default();
                    return Err(GarminError::Http(code, sanitize_http_error_body(code, &text)));
                }
            }
        }
        Err(GarminError::RateLimited)
    }

    pub async fn download_fit_bytes(&self, activity_id: i64) -> Result<Vec<u8>, GarminError> {
        let zip_bytes = self
            .get_bytes(&format!("/download-service/files/activity/{activity_id}"), &[], "*/*")
            .await?;
        Self::unpack_fit_zip(zip_bytes)
    }

    pub async fn download_fit_bytes_fast_429(&self, activity_id: i64) -> Result<Vec<u8>, GarminError> {
        let zip_bytes = self
            .get_bytes_inner(
                &format!("/download-service/files/activity/{activity_id}"),
                &[],
                "*/*",
                false,
            )
            .await?;
        Self::unpack_fit_zip(zip_bytes)
    }

    pub fn unpack_fit_zip(zip_bytes: Vec<u8>) -> Result<Vec<u8>, GarminError> {
        const MAX_FIT_UNCOMPRESSED_BYTES: u64 = 50 * 1024 * 1024;
        if zip_bytes.len() >= 12 && &zip_bytes[8..12] == b".FIT" {
            if (zip_bytes.len() as u64) > MAX_FIT_UNCOMPRESSED_BYTES {
                return Err(GarminError::Zip(
                    "Raw FIT file exceeds 50 MB uncompressed limit".to_string(),
                ));
            }
            return Ok(zip_bytes);
        }
        let cursor = Cursor::new(zip_bytes);
        let mut archive = zip::ZipArchive::new(cursor).map_err(|e| GarminError::Zip(e.to_string()))?;
        let archive_len = archive.len();
        for i in 0..archive_len {
            let file = archive.by_index(i).map_err(|e| GarminError::Zip(e.to_string()))?;
            let entry_name = file.name().map_err(|e| GarminError::Zip(e.to_string()))?;
            if entry_name.to_lowercase().ends_with(".fit") || archive_len == 1 {
                if file.size() > MAX_FIT_UNCOMPRESSED_BYTES {
                    return Err(GarminError::Zip(format!(
                        "Activity FIT entry exceeds 50 MB uncompressed limit ({} bytes)",
                        file.size()
                    )));
                }
                let mut out = Vec::new();
                file.take(MAX_FIT_UNCOMPRESSED_BYTES + 1)
                    .read_to_end(&mut out)
                    .map_err(|e| GarminError::Zip(e.to_string()))?;
                if (out.len() as u64) > MAX_FIT_UNCOMPRESSED_BYTES {
                    return Err(GarminError::Zip(
                        "Activity FIT entry exceeded 50 MB uncompressed limit while reading".to_string(),
                    ));
                }
                return Ok(out);
            }
        }
        Err(GarminError::Zip("No .fit file found in activity ZIP".to_string()))
    }

    pub async fn sync_recent(&self, days_back: i64) -> Result<(Vec<ActivityRecord>, Vec<DayRecord>), GarminError> {
        let now_utc = Utc::now();
        let end_date = Local::now().date_naive().max(now_utc.date_naive());
        let start_date = end_date - Duration::days(days_back.max(1));
        let start_str = start_date.format("%Y-%m-%d").to_string();

        // 1. Activities
        let act_bytes = self
            .get_bytes(
                "/activitylist-service/activities/search/activities",
                &[("start", "0"), ("limit", "100"), ("startDate", &start_str)],
                "application/json",
            )
            .await?;
        let dtos: Vec<ActivityDTO> = serde_json::from_slice(&act_bytes).unwrap_or_default();
        let mut activities = Vec::with_capacity(dtos.len());
        for dto in dtos {
            let (dto_gear_uuid, dto_shoe_name) = extract_activity_dto_gear(&dto);
            activities.push(ActivityRecord {
                garmin_id: dto.activity_id,
                name: dto.activity_name.unwrap_or_default(),
                type_key: dto.activity_type.and_then(|t| t.type_key).unwrap_or_else(|| "other".to_string()),
                start_iso: dto.start_time_local.unwrap_or_else(|| now_utc.to_rfc3339()),
                distance_m: dto.distance.unwrap_or(0.0),
                duration_sec: dto.duration.unwrap_or(0.0),
                moving_duration_sec: dto.moving_duration.or(dto.duration).unwrap_or(0.0),
                elevation_gain_m: dto.elevation_gain.unwrap_or(0.0),
                average_hr: dto.average_hr,
                max_hr: dto.max_hr,
                cadence_spm: dto.average_running_cadence_in_steps_per_minute,
                training_load: dto.activity_training_load,
                average_power_w: dto.avg_power,
                shoe_name: dto_shoe_name,
                gear_uuid: dto_gear_uuid,
                is_hyrox: None,
                post_run_context: None,
                fit_temp_source: None,
                garmin_notes: normalize_optional_text(dto.description),
                is_pr: dto.is_pr,
                start_latitude: dto.start_latitude,
                start_longitude: dto.start_longitude,
            });
        }

        // 2. Daily summaries + Sleep + HRV + Steps + Body Battery (chunked <= 28 days per call)
        let days = self.sync_wellness_range(start_date, end_date).await;
        Ok((activities, days))
    }

    /// Full lifetime activity pagination + 365-day wellness backfill on first sync,
    /// or incremental 35-day sync when `initial_backfill` is false.
    pub async fn sync_lifetime_and_wellness(
        &self,
        initial_backfill: bool,
    ) -> Result<(Vec<ActivityRecord>, Vec<DayRecord>), GarminError> {
        self.sync_lifetime_and_wellness_with_progress(initial_backfill, |_, _, _, _| {})
            .await
    }

    pub async fn sync_lifetime_and_wellness_with_progress<F>(
        &self,
        initial_backfill: bool,
        mut on_progress: F,
    ) -> Result<(Vec<ActivityRecord>, Vec<DayRecord>), GarminError>
    where
        F: FnMut(&str, usize, usize, String),
    {
        if !initial_backfill {
            on_progress(
                "fetching",
                1,
                0,
                "Fetching recent Garmin activities & wellness…".to_string(),
            );
            let res = self.sync_recent(35).await?;
            on_progress(
                "fetching",
                1,
                res.0.len(),
                format!("Fetched {} recent activities…", res.0.len()),
            );
            return Ok(res);
        }

        let now_utc = Utc::now();
        let mut activities = Vec::new();
        let mut start = 0usize;
        const PAGE_SIZE: usize = 100;
        const MAX_PAGES: usize = 100;

        for page_idx in 0..MAX_PAGES {
            let page_num = page_idx + 1;
            let start_param = start.to_string();
            let limit_param = PAGE_SIZE.to_string();
            on_progress(
                "fetching",
                page_num,
                activities.len(),
                format!(
                    "Fetching Garmin history page {page_num} ({} activities)…",
                    activities.len()
                ),
            );
            let act_bytes = self
                .get_bytes(
                    "/activitylist-service/activities/search/activities",
                    &[("start", &start_param), ("limit", &limit_param)],
                    "application/json",
                )
                .await?;
            let dtos: Vec<ActivityDTO> = serde_json::from_slice(&act_bytes).unwrap_or_default();
            let count = dtos.len();
            for dto in dtos {
                let (dto_gear_uuid, dto_shoe_name) = extract_activity_dto_gear(&dto);
                activities.push(ActivityRecord {
                    garmin_id: dto.activity_id,
                    name: dto.activity_name.unwrap_or_default(),
                    type_key: dto
                        .activity_type
                        .and_then(|t| t.type_key)
                        .unwrap_or_else(|| "other".to_string()),
                    start_iso: dto.start_time_local.unwrap_or_else(|| now_utc.to_rfc3339()),
                    distance_m: dto.distance.unwrap_or(0.0),
                    duration_sec: dto.duration.unwrap_or(0.0),
                    moving_duration_sec: dto.moving_duration.or(dto.duration).unwrap_or(0.0),
                    elevation_gain_m: dto.elevation_gain.unwrap_or(0.0),
                    average_hr: dto.average_hr,
                    max_hr: dto.max_hr,
                    cadence_spm: dto.average_running_cadence_in_steps_per_minute,
                    training_load: dto.activity_training_load,
                    average_power_w: dto.avg_power,
                    shoe_name: dto_shoe_name,
                    gear_uuid: dto_gear_uuid,
                    is_hyrox: None,
                    post_run_context: None,
                    fit_temp_source: None,
                    garmin_notes: normalize_optional_text(dto.description),
                    is_pr: dto.is_pr,
                    start_latitude: dto.start_latitude,
                    start_longitude: dto.start_longitude,
                });
            }
            on_progress(
                "fetching",
                page_num,
                activities.len(),
                format!(
                    "Fetching Garmin history page {page_num} ({} activities)…",
                    activities.len()
                ),
            );
            if count < PAGE_SIZE {
                break;
            }
            start += PAGE_SIZE;
        }

        // 365-day wellness backfill in 28-day chunks (Garmin Personal API limit)
        on_progress(
            "fetching",
            (activities.len() / PAGE_SIZE).max(1),
            activities.len(),
            format!(
                "Fetching 365-day wellness & sleep history ({} activities fetched)…",
                activities.len()
            ),
        );
        let end_date = Local::now().date_naive().max(now_utc.date_naive());
        let earliest = end_date - Duration::days(364);
        let days = self.sync_wellness_range(earliest, end_date).await;
        Ok((activities, days))
    }

    async fn sync_wellness_range(&self, earliest: NaiveDate, end_date: NaiveDate) -> Vec<DayRecord> {
        let mut days_map: HashMap<String, DayRecord> = HashMap::new();
        for (chunk_start, chunk_end) in chunk_date_range(earliest, end_date, WELLNESS_CHUNK_DAYS) {
            let s_str = chunk_start.format("%Y-%m-%d").to_string();
            let e_str = chunk_end.format("%Y-%m-%d").to_string();

            match self
                .get_bytes(
                    "/usersummary-service/v2/dailysummaries",
                    &[("startDate", &s_str), ("endDate", &e_str)],
                    "application/json",
                )
                .await
            {
                Ok(bytes) => parse_daily_summaries_json(&bytes, &mut days_map),
                Err(err) => eprintln!("Garmin dailysummaries skipped ({s_str}..{e_str}): {err}"),
            }

            match self
                .get_bytes(
                    "/sleep-service/sleep/dailySleepSummariesByDate",
                    &[("startDate", &s_str), ("endDate", &e_str)],
                    "application/json",
                )
                .await
            {
                Ok(bytes) => parse_sleep_summaries_json(&bytes, &mut days_map),
                Err(err) => eprintln!("Garmin sleep skipped ({s_str}..{e_str}): {err}"),
            }

            match self
                .get_bytes(
                    &format!("/hrv-service/hrv/daily/{s_str}/{e_str}"),
                    &[],
                    "application/json",
                )
                .await
            {
                Ok(bytes) => parse_hrv_range_json(&bytes, &mut days_map),
                Err(err) => eprintln!("Garmin HRV skipped ({s_str}..{e_str}): {err}"),
            }

            match self
                .get_bytes(
                    &format!("/usersummary-service/stats/steps/daily/{s_str}/{e_str}"),
                    &[],
                    "application/json",
                )
                .await
            {
                Ok(bytes) => parse_steps_json(&bytes, &mut days_map),
                Err(err) => eprintln!("Garmin steps skipped ({s_str}..{e_str}): {err}"),
            }
        }

        // Intraday Body Battery curve for the most recent 3 days (96 chunks/day ~ every 15 min / 6 min)
        let bb_start = (end_date - Duration::days(2)).max(earliest);
        let bb_s_str = bb_start.format("%Y-%m-%d").to_string();
        let bb_e_str = end_date.format("%Y-%m-%d").to_string();
        match self
            .get_bytes(
                "/wellness-service/wellness/bodyBattery/reports/daily",
                &[
                    ("startDate", &bb_s_str),
                    ("endDate", &bb_e_str),
                    ("chunks", "96"),
                ],
                "application/json",
            )
            .await
        {
            Ok(bytes) => parse_body_battery_days_json(&bytes, &mut days_map),
            Err(err) => eprintln!("Garmin bodyBattery intraday skipped ({bb_s_str}..{bb_e_str}): {err}"),
        }

        let mut days: Vec<DayRecord> = days_map.into_values().collect();
        days.sort_by(|a, b| b.date.cmp(&a.date));
        days
    }

    pub async fn fetch_today_body_battery(&self) -> Result<Option<DayRecord>, GarminError> {
        let today = Local::now().date_naive();
        let today_str = today.format("%Y-%m-%d").to_string();
        let mut days_map: HashMap<String, DayRecord> = HashMap::new();

        let bb_bytes = self
            .get_bytes(
                "/wellness-service/wellness/bodyBattery/reports/daily",
                &[
                    ("startDate", &today_str),
                    ("endDate", &today_str),
                    ("chunks", "96"),
                ],
                "application/json",
            )
            .await?;
        parse_body_battery_days_json(&bb_bytes, &mut days_map);

        if let Ok(sum_bytes) = self
            .get_bytes(
                "/usersummary-service/v2/dailysummaries",
                &[("startDate", &today_str), ("endDate", &today_str)],
                "application/json",
            )
            .await
        {
            parse_daily_summaries_json(&sum_bytes, &mut days_map);
        }

        Ok(days_map.remove(&today_str))
    }

    /// Intraday 5-min overnight HRV readings for `date` (`GET /hrv-service/hrv/{date}`).
    pub async fn fetch_hrv_night(&self, date: &str) -> Result<NightHrvDetail, GarminError> {
        let valid_date = crate::models::validate_iso_date(date)
            .map_err(|e| GarminError::Http(400, e))?;
        let bytes = self
            .get_bytes(&format!("/hrv-service/hrv/{valid_date}"), &[], "application/json")
            .await?;
        Ok(parse_hrv_night_json(&valid_date, &bytes))
    }

    /// Lightweight metadata-only fetch for a single activity (`/activity-service/activity/{activityId}`)
    /// without re-downloading its `.fit` binary.
    pub async fn fetch_activity_metadata(&self, activity_id: i64) -> Result<ActivityMetadataUpdate, GarminError> {
        let bytes = self
            .get_bytes(
                &format!("/activity-service/activity/{activity_id}"),
                &[],
                "application/json",
            )
            .await?;
        let detail: ActivityDetailDTO = serde_json::from_slice(&bytes)
            .unwrap_or(ActivityDetailDTO {
                activity_name: None,
                description: None,
                metadata_dto: None,
                summary_dto: None,
            });
        let name = normalize_optional_text(
            detail.activity_name.or_else(|| {
                detail
                    .summary_dto
                    .as_ref()
                    .and_then(|v| v.get("activityName"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            }),
        );
        let notes = normalize_optional_text(
            detail
                .description
                .or_else(|| {
                    detail
                        .metadata_dto
                        .as_ref()
                        .and_then(|v| v.get("description"))
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                })
                .or_else(|| {
                    detail
                        .summary_dto
                        .as_ref()
                        .and_then(|v| v.get("description"))
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                }),
        );
        Ok(ActivityMetadataUpdate {
            garmin_id: activity_id,
            name,
            garmin_notes: notes,
        })
    }

    /// Metadata-only search over the rolling window (minimum 7 days) to capture notes/titles edited
    /// in Garmin Connect after initial `.FIT` upload.
    pub async fn fetch_recent_activity_metadata(
        &self,
        days_back: i64,
    ) -> Result<Vec<ActivityMetadataUpdate>, GarminError> {
        let start_str = (Utc::now() - Duration::days(days_back.max(7)))
            .format("%Y-%m-%d")
            .to_string();
        let bytes = self
            .get_bytes(
                "/activitylist-service/activities/search/activities",
                &[("start", "0"), ("limit", "100"), ("startDate", &start_str)],
                "application/json",
            )
            .await?;
        let dtos: Vec<ActivityDTO> = serde_json::from_slice(&bytes).unwrap_or_default();
        Ok(dtos
            .into_iter()
            .map(|dto| ActivityMetadataUpdate {
                garmin_id: dto.activity_id,
                name: normalize_optional_text(dto.activity_name),
                garmin_notes: normalize_optional_text(dto.description),
            })
            .collect())
    }

    pub async fn sync_weights(&self, days_back: i64) -> Vec<WeightEntry> {
        let now = Utc::now();
        let mut by_epoch: HashMap<i64, WeightEntry> = HashMap::new();
        let mut chunk_end = now;
        let earliest = now - Duration::days(days_back.max(1));

        while chunk_end > earliest {
            let chunk_start = (chunk_end - Duration::days(35)).max(earliest);
            let s_str = chunk_start.format("%Y-%m-%d").to_string();
            let e_str = chunk_end.format("%Y-%m-%d").to_string();
            let path = format!("/weight-service/weight/range/{s_str}/{e_str}");
            if let Ok(bytes) = self
                .get_bytes(&path, &[("includeAll", "true")], "application/json")
                .await
            {
                for entry in parse_weight_range_json(&bytes) {
                    by_epoch.insert(entry.timestamp_epoch_sec, entry);
                }
            }
            chunk_end = chunk_start - Duration::days(1);
        }

        let mut out: Vec<WeightEntry> = by_epoch.into_values().collect();
        out.sort_by(|a, b| b.timestamp_epoch_sec.cmp(&a.timestamp_epoch_sec));
        out
    }

    /// Best-effort Garmin Connect gear sync that NEVER fails global sync.
    /// Returns `Some(reason)` when Garmin gear endpoints are unavailable (504/403/404/429/timeout),
    /// or `None` when gear metadata succeeded.
    pub async fn sync_garmin_gear(
        &self,
        store: &SharedStore,
        db: &Database,
        activities: &[ActivityRecord],
    ) -> Option<String> {
        let format_unavail = |err: &GarminError| -> String {
            match err {
                GarminError::Http(code, msg) => {
                    if msg.starts_with("Garmin server temporarily unavailable") {
                        format!("{msg} — shoes will still auto-detect from synced .FIT runs (or index historical .FIT files via Records)")
                    } else {
                        format!("Garmin gear sync unavailable (HTTP {code}) — shoes will still auto-detect from synced .FIT runs (or index historical .FIT files via Records)")
                    }
                }
                _ => "Garmin gear sync unavailable right now — shoes will still auto-detect from synced .FIT runs (or index historical .FIT files via Records)".to_string(),
            }
        };

        // 1. Resolve userProfilePk via socialProfile (10s timeout; circuit-break on error).
        let mut resolved_pk: Option<i64> = None;
        match self
            .get_bytes_with_timeout("/userprofile-service/socialProfile", &[], "application/json", 10)
            .await
        {
            Ok(bytes) => {
                if let Ok(dto) = serde_json::from_slice::<SocialProfileDTO>(&bytes) {
                    resolved_pk = dto.resolved_pk();
                }
            }
            Err(err) => {
                eprintln!("[gear] socialProfile unavailable (circuit-breaking): {err}");
                return Some(format_unavail(&err));
            }
        }

        if resolved_pk.is_none() {
            if let Ok(bytes) = self
                .get_bytes_with_timeout(
                    "/userprofile-service/userprofile/settings",
                    &[],
                    "application/json",
                    10,
                )
                .await
            {
                if let Ok(dto) = serde_json::from_slice::<SocialProfileDTO>(&bytes) {
                    resolved_pk = dto.resolved_pk();
                }
            }
        }

        let Some(pk) = resolved_pk else {
            return Some(
                "Garmin gear sync unavailable right now — shoes will still auto-detect from synced .FIT runs (or index historical .FIT files via Records)".to_string(),
            );
        };

        // 2. Fetch gear list via /gear-service/gear/filterGear?userProfilePk=<pk> (10s timeout).
        let pk_str = pk.to_string();
        let gear_dtos: Vec<GarminGearDTO> = match self
            .get_bytes_with_timeout(
                "/gear-service/gear/filterGear",
                &[("userProfilePk", &pk_str)],
                "application/json",
                10,
            )
            .await
        {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(err) => {
                eprintln!("[gear] filterGear unavailable (circuit-breaking): {err}");
                return Some(format_unavail(&err));
            }
        };

        let footwear_dtos: Vec<GarminGearDTO> = gear_dtos
            .into_iter()
            .filter(|d| d.is_footwear())
            .collect();

        // 3. Fetch optional stats per shoe (8s timeout, break immediately on first error).
        let mut stats_circuit_broken = false;
        let now_iso = Utc::now().to_rfc3339();
        let mut synced_items: Vec<(String, String, GearGarminMeta, bool)> = Vec::new();

        for dto in footwear_dtos {
            let raw_uuid = dto.uuid.as_deref().map(str::trim).unwrap_or("");
            let formatted_uuid = format_gear_uuid(raw_uuid);
            if normalize_gear_uuid(&formatted_uuid).is_empty() {
                continue;
            }
            let Some(name) = dto.resolved_name() else {
                continue;
            };

            let mut stats: Option<GarminGearStatsDTO> = None;
            if !stats_circuit_broken {
                match self
                    .get_bytes_with_timeout(
                        &format!("/gear-service/gear/stats/{formatted_uuid}"),
                        &[],
                        "application/json",
                        8,
                    )
                    .await
                {
                    Ok(bytes) => {
                        stats = serde_json::from_slice(&bytes).ok();
                    }
                    Err(err) => {
                        eprintln!("[gear] gearStats unavailable (circuit-breaking stats): {err}");
                        stats_circuit_broken = true;
                    }
                }
            }

            let is_retired = dto.is_retired();
            let meta = GearGarminMeta {
                name: Some(name.clone()),
                brand: dto
                    .gear_make_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                model: dto
                    .gear_model_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                gear_type: dto
                    .gear_type_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| Some("Shoes".to_string())),
                status: Some(if is_retired { "RETIRED" } else { "ACTIVE" }.to_string()),
                distance_used_m: stats.as_ref().and_then(|s| s.total_distance),
                activities_linked: stats.as_ref().and_then(|s| s.total_activities),
                max_usage_distance_m: dto.maximum_meters,
                first_use: dto.date_begin.clone(),
                retrieved_at: Some(now_iso.clone()),
            };
            synced_items.push((formatted_uuid, name, meta, is_retired));
        }

        if synced_items.is_empty() {
            return Some(
                "No Garmin footwear returned — assign shoes to runs in Garmin Connect and sync, or index historical .FIT files via Records".to_string(),
            );
        }

        // Merge into gear_inventory.json atomically without overwriting user-edited fields.
        let mut inventory: GearInventoryFile = store
            .read_json("gear_inventory.json")
            .ok()
            .flatten()
            .unwrap_or(GearInventoryFile {
                version: 1,
                revision: 0,
                updated_at: now_iso.clone(),
                updated_by: "splits-win".to_string(),
                items: HashMap::new(),
                pending: Vec::new(),
            });

        let mut did_change = false;
        for (formatted_uuid, name, incoming_meta, is_retired) in &synced_items {
            let norm_uuid = normalize_gear_uuid(formatted_uuid);
            let existing_key = inventory
                .items
                .keys()
                .find(|k| {
                    let nk = normalize_gear_uuid(k);
                    (!nk.is_empty() && nk == norm_uuid) || k.eq_ignore_ascii_case(formatted_uuid)
                })
                .cloned()
                .unwrap_or_else(|| formatted_uuid.clone());

            if let Some(item) = inventory.items.get_mut(&existing_key) {
                let prev = item.garmin.as_ref();
                let meta_changed = prev.and_then(|p| p.name.as_deref()) != incoming_meta.name.as_deref()
                    || prev.and_then(|p| p.brand.as_deref()) != incoming_meta.brand.as_deref()
                    || prev.and_then(|p| p.model.as_deref()) != incoming_meta.model.as_deref()
                    || prev.and_then(|p| p.gear_type.as_deref()) != incoming_meta.gear_type.as_deref()
                    || prev.and_then(|p| p.status.as_deref()) != incoming_meta.status.as_deref()
                    || prev.and_then(|p| p.distance_used_m) != incoming_meta.distance_used_m
                    || prev.and_then(|p| p.activities_linked) != incoming_meta.activities_linked
                    || prev.and_then(|p| p.max_usage_distance_m) != incoming_meta.max_usage_distance_m
                    || prev.and_then(|p| p.first_use.as_deref()) != incoming_meta.first_use.as_deref();
                if meta_changed {
                    item.garmin = Some(incoming_meta.clone());
                    did_change = true;
                }
                if item.pending_naming == Some(true) {
                    item.alias = Some(name.clone());
                    item.pending_naming = None;
                    inventory
                        .pending
                        .retain(|p| normalize_gear_uuid(&p.uuid) != norm_uuid);
                    did_change = true;
                }
            } else {
                let threshold_km = incoming_meta
                    .max_usage_distance_m
                    .filter(|&m| m > 0.0 && m.is_finite())
                    .map(|m| ((m / 1000.0) * 10.0).rounded_1())
                    .unwrap_or(600.0);
                let status_str = if *is_retired { "retired" } else { "eligible" };
                inventory.items.insert(
                    existing_key,
                    GearItem {
                        garmin: Some(incoming_meta.clone()),
                        alias: Some(name.clone()),
                        notes: None,
                        eligibility: Some(GearEligibility::Detailed {
                            status: status_str.to_string(),
                            decided_on: None,
                            decided_with: Some("garmin-sync".to_string()),
                            reason: None,
                        }),
                        pending_naming: None,
                        retirement_threshold_km: Some(threshold_km),
                        initial_km: Some(0.0),
                        gate_reason: None,
                    },
                );
                inventory
                    .pending
                    .retain(|p| normalize_gear_uuid(&p.uuid) != norm_uuid);
                did_change = true;
            }
        }

        if did_change {
            inventory.revision += 1;
            inventory.updated_at = now_iso;
            inventory.updated_by = "garmin-sync".to_string();
            let _ = store.write_json_atomic("gear_inventory.json", &inventory);
        }

        // 4. Cap per-activity gear lookups to 8 most recent unlinked non-HYROX runs (8s timeout, break on first error).
        let mut recent_unlinked: Vec<&ActivityRecord> = activities
            .iter()
            .filter(|a| {
                classify_sport_family(&a.type_key) == SportFamily::Running
                    && a.is_hyrox != Some(true)
                    && a.gear_uuid
                        .as_deref()
                        .map(normalize_gear_uuid)
                        .map_or(true, |n| n.is_empty())
                    && a.shoe_name
                        .as_deref()
                        .map(str::trim)
                        .map_or(true, |s| s.is_empty())
            })
            .collect();
        recent_unlinked.sort_by(|a, b| b.start_iso.cmp(&a.start_iso));
        recent_unlinked.truncate(8);

        for act in recent_unlinked {
            let act_id_str = act.garmin_id.to_string();
            match self
                .get_bytes_with_timeout(
                    "/gear-service/gear",
                    &[("activityId", &act_id_str)],
                    "application/json",
                    8,
                )
                .await
            {
                Ok(bytes) => {
                    let act_gear: Vec<GarminGearDTO> =
                        serde_json::from_slice(&bytes).unwrap_or_default();
                    if let Some(shoe) = act_gear.into_iter().find(|d| d.is_footwear()) {
                        let shoe_uuid = shoe
                            .uuid
                            .as_deref()
                            .map(format_gear_uuid)
                            .filter(|s| !normalize_gear_uuid(s).is_empty());
                        let shoe_name = shoe.resolved_name();
                        if shoe_uuid.is_some() || shoe_name.is_some() {
                            let _ = db.set_activity_gear(
                                act.garmin_id,
                                shoe_uuid.as_deref(),
                                shoe_name.as_deref(),
                            );
                        }
                    }
                }
                Err(err) => {
                    eprintln!("[gear] activity gear unavailable (circuit-breaking): {err}");
                    break;
                }
            }
        }

        None
    }
}

fn parse_weight_timestamp_epoch(metric: &serde_json::Value) -> Option<i64> {
    if let Some(ts) = metric.get("timestampGMT") {
        if let Some(n) = ts.as_f64().filter(|&v| v > 0.0) {
            return Some(if n > 10_000_000_000.0 {
                (n / 1000.0).round() as i64
            } else {
                n.round() as i64
            });
        }
        if let Some(s) = ts.as_str() {
            let trimmed = s.trim();
            if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
                return Some(dt.with_timezone(&Utc).timestamp());
            }
            let prefix: String = trimmed.chars().take(19).collect();
            for fmt in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S"] {
                if let Ok(ndt) = NaiveDateTime::parse_from_str(&prefix, fmt) {
                    return Some(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc).timestamp());
                }
            }
        }
    }
    if let Some(n) = metric.get("date").and_then(|v| v.as_f64()).filter(|&v| v > 0.0) {
        return Some(if n > 10_000_000_000.0 {
            (n / 1000.0).round() as i64
        } else {
            n.round() as i64
        });
    }
    if let Some(cal) = metric.get("calendarDate").and_then(|v| v.as_str()) {
        if let Ok(nd) = NaiveDate::parse_from_str(cal.trim(), "%Y-%m-%d") {
            if let Some(ndt) = nd.and_hms_opt(0, 0, 0) {
                return Some(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc).timestamp());
            }
        }
    }
    None
}

fn normalize_mass_kg(raw: Option<f64>) -> Option<f64> {
    let v = raw.filter(|&x| x > 0.0)?;
    let kg = if v > 500.0 { v / 1000.0 } else { v };
    Some((kg * 100.0).round() / 100.0)
}

pub fn parse_weight_range_json(bytes: &[u8]) -> Vec<WeightEntry> {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Vec::new();
    };
    let mut raw_metrics = Vec::new();
    if let Some(summaries) = val.get("dailyWeightSummaries").and_then(|v| v.as_array()) {
        for s in summaries {
            if let Some(all) = s.get("allWeightMetrics").and_then(|v| v.as_array()) {
                if !all.is_empty() {
                    raw_metrics.extend(all.iter().cloned());
                    continue;
                }
            }
            if let Some(latest) = s.get("latestWeight") {
                if !latest.is_null() {
                    raw_metrics.push(latest.clone());
                }
            }
        }
    }
    if let Some(list) = val.get("dateWeightList").and_then(|v| v.as_array()) {
        raw_metrics.extend(list.iter().cloned());
    }

    let mut by_epoch: HashMap<i64, WeightEntry> = HashMap::new();
    for m in raw_metrics {
        let Some(weight_kg) = normalize_mass_kg(m.get("weight").and_then(|v| v.as_f64())) else {
            continue;
        };
        let Some(epoch) = parse_weight_timestamp_epoch(&m) else {
            continue;
        };
        let iso = DateTime::<Utc>::from_timestamp(epoch, 0)
            .map(|d| d.to_rfc3339())
            .unwrap_or_else(|| epoch.to_string());
        let is_manual = m
            .get("sourceType")
            .and_then(|v| v.as_str())
            .map(|s| s.to_uppercase().contains("MANUAL"))
            .unwrap_or(false);
        let prev = by_epoch.get(&epoch);
        let merged_source = if is_manual {
            prev.map(|p| p.source.clone()).unwrap_or_else(|| "manual".to_string())
        } else {
            "garmin_scale".to_string()
        };
        by_epoch.insert(
            epoch,
            WeightEntry {
                timestamp_epoch_sec: epoch,
                timestamp_iso: iso,
                weight_kg,
                body_fat_pct: m
                    .get("bodyFat")
                    .and_then(|v| v.as_f64())
                    .map(|v| (v * 10.0).round() / 10.0)
                    .or_else(|| prev.and_then(|p| p.body_fat_pct)),
                body_water_pct: m
                    .get("bodyWater")
                    .and_then(|v| v.as_f64())
                    .map(|v| (v * 10.0).round() / 10.0)
                    .or_else(|| prev.and_then(|p| p.body_water_pct)),
                muscle_mass_kg: normalize_mass_kg(m.get("muscleMass").and_then(|v| v.as_f64()))
                    .or_else(|| prev.and_then(|p| p.muscle_mass_kg)),
                source: merged_source,
            },
        );
    }

    let mut entries: Vec<WeightEntry> = by_epoch.into_values().collect();
    entries.sort_by(|a, b| b.timestamp_epoch_sec.cmp(&a.timestamp_epoch_sec));
    entries
}

pub fn chunk_date_range(
    start: NaiveDate,
    end: NaiveDate,
    max_days_inclusive: i64,
) -> Vec<(NaiveDate, NaiveDate)> {
    if end < start {
        return Vec::new();
    }
    let span = max_days_inclusive.max(1);
    let mut chunks = Vec::new();
    let mut chunk_end = end;
    while chunk_end >= start {
        let chunk_start = (chunk_end - Duration::days(span - 1)).max(start);
        chunks.push((chunk_start, chunk_end));
        if chunk_start <= start {
            break;
        }
        chunk_end = chunk_start - Duration::days(1);
    }
    chunks
}

fn json_opt_i32(val: Option<&serde_json::Value>) -> Option<i32> {
    let v = val?;
    if v.is_null() {
        return None;
    }
    if let Some(n) = v.as_i64() {
        return i32::try_from(n).ok();
    }
    if let Some(n) = v.as_u64() {
        return i32::try_from(n).ok();
    }
    if let Some(f) = v.as_f64().filter(|x| x.is_finite()) {
        return Some(f.round() as i32);
    }
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if let Ok(i) = trimmed.parse::<i32>() {
            return Some(i);
        }
        if let Some(f) = trimmed.parse::<f64>().ok().filter(|x| x.is_finite()) {
            return Some(f.round() as i32);
        }
    }
    None
}

fn json_opt_f64(val: Option<&serde_json::Value>) -> Option<f64> {
    let v = val?;
    if v.is_null() {
        return None;
    }
    if let Some(f) = v.as_f64().filter(|x| x.is_finite()) {
        return Some(f);
    }
    v.as_str()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|x| x.is_finite())
}

fn json_opt_nonempty_str(val: Option<&serde_json::Value>) -> Option<String> {
    val.and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn format_garmin_local_timestamp(val: Option<&serde_json::Value>) -> Option<String> {
    let v = val?;
    if v.is_null() {
        return None;
    }
    if let Some(num) = v.as_f64().filter(|x| x.is_finite() && *x > 0.0) {
        let ms = if num > 10_000_000_000.0 {
            num.round() as i64
        } else {
            (num * 1000.0).round() as i64
        };
        if let Some(dt) = DateTime::<Utc>::from_timestamp_millis(ms) {
            return Some(dt.format("%Y-%m-%dT%H:%M:%S").to_string());
        }
    }
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if trimmed.len() >= 19 {
            let normalized = trimmed[..19].replace(' ', "T");
            if NaiveDateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S").is_ok() {
                return Some(normalized);
            }
        }
    }
    None
}

fn format_garmin_gmt_to_local_timestamp(val: Option<&serde_json::Value>) -> Option<String> {
    let v = val?;
    if v.is_null() {
        return None;
    }
    if let Some(num) = v.as_f64().filter(|x| x.is_finite() && *x > 0.0) {
        let ms = if num > 10_000_000_000.0 {
            num.round() as i64
        } else {
            (num * 1000.0).round() as i64
        };
        if let Some(dt) = DateTime::<Utc>::from_timestamp_millis(ms) {
            return Some(dt.with_timezone(&Local).format("%Y-%m-%dT%H:%M:%S").to_string());
        }
    }
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
            return Some(dt.with_timezone(&Local).format("%Y-%m-%dT%H:%M:%S").to_string());
        }
        if trimmed.len() >= 19 {
            let prefix = trimmed[..19].replace(' ', "T");
            if let Ok(ndt) = NaiveDateTime::parse_from_str(&prefix, "%Y-%m-%dT%H:%M:%S") {
                let dt = DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc);
                return Some(dt.with_timezone(&Local).format("%Y-%m-%dT%H:%M:%S").to_string());
            }
        }
    }
    None
}

pub fn parse_daily_summaries_json(bytes: &[u8], days_map: &mut HashMap<String, DayRecord>) {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return;
    };
    let items: &[serde_json::Value] = if let Some(arr) = val.get("data").and_then(|v| v.as_array()) {
        arr.as_slice()
    } else if let Some(arr) = val.as_array() {
        arr.as_slice()
    } else {
        return;
    };

    for d in items {
        let Some(date) = json_opt_nonempty_str(d.get("calendarDate")) else {
            continue;
        };
        let entry = days_map.entry(date.clone()).or_insert_with(|| empty_day(&date));
        if let Some(rhr) = json_opt_i32(d.pointer("/heartRate/restingValue")).filter(|&v| v > 0) {
            entry.resting_hr = Some(rhr);
        }
        if let Some(stress) = json_opt_i32(d.pointer("/stress/avgLevel")).filter(|&v| v >= 0) {
            entry.stress_avg = Some(stress);
        }
        if let Some(bb) = d.get("bodyBattery") {
            if let Some(max_v) = json_opt_i32(bb.get("maxValue")).or_else(|| json_opt_i32(bb.get("max"))) {
                entry.body_battery_high = Some(max_v);
            }
            if let Some(min_v) = json_opt_i32(bb.get("minValue")).or_else(|| json_opt_i32(bb.get("min"))) {
                entry.body_battery_low = Some(min_v);
            }
            if let Some(ch_v) = json_opt_i32(bb.get("chargedValue")).or_else(|| json_opt_i32(bb.get("charged"))) {
                entry.body_battery_charged = Some(ch_v);
            }
            if let Some(dr_v) = json_opt_i32(bb.get("drainedValue")).or_else(|| json_opt_i32(bb.get("drained"))) {
                entry.body_battery_drained = Some(dr_v);
            }
            if let Some(lat_v) = json_opt_i32(bb.get("latestValue")).or_else(|| json_opt_i32(bb.get("mostRecentValue"))) {
                entry.body_battery_latest = Some(lat_v);
            }
        }
        if let Some(steps_obj) = d.pointer("/movement/steps") {
            if let Some(steps) = json_opt_i32(steps_obj.get("count")).or_else(|| json_opt_i32(steps_obj.get("value"))) {
                entry.steps = Some(steps);
            }
            if let Some(goal) = json_opt_i32(steps_obj.get("goal")) {
                entry.step_goal = Some(goal);
            }
        }
    }
}

pub fn parse_sleep_summaries_json(bytes: &[u8], days_map: &mut HashMap<String, DayRecord>) {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return;
    };
    let single_slice: [serde_json::Value; 1];
    let items: &[serde_json::Value] = if let Some(arr) = val.as_array() {
        arr.as_slice()
    } else if let Some(arr) = val.get("data").and_then(|v| v.as_array()) {
        arr.as_slice()
    } else if let Some(arr) = val.get("dailySleepSummaries").and_then(|v| v.as_array()) {
        arr.as_slice()
    } else if val.is_object() {
        single_slice = [val];
        &single_slice
    } else {
        return;
    };

    for outer in items {
        let dto = outer
            .get("dailySleepDTO")
            .filter(|v| v.is_object())
            .unwrap_or(outer);
        let Some(date) = json_opt_nonempty_str(dto.get("calendarDate"))
            .or_else(|| json_opt_nonempty_str(outer.get("calendarDate")))
        else {
            continue;
        };
        let Some(sleep_sec) = json_opt_i32(dto.get("sleepTimeSeconds"))
            .or_else(|| json_opt_i32(outer.get("sleepTimeSeconds")))
            .filter(|&s| s > 0)
        else {
            continue;
        };

        let score = json_opt_i32(dto.pointer("/sleepScores/overall/value"))
            .or_else(|| json_opt_i32(outer.pointer("/sleepScores/overall/value")))
            .or_else(|| json_opt_i32(dto.pointer("/sleepScores/overall")))
            .or_else(|| json_opt_i32(outer.pointer("/sleepScores/overall")))
            .or_else(|| json_opt_i32(dto.get("sleepScore")))
            .or_else(|| json_opt_i32(outer.get("sleepScore")))
            .or_else(|| json_opt_i32(dto.get("overallSleepScore")))
            .or_else(|| json_opt_i32(outer.get("overallSleepScore")));

        let deep = json_opt_i32(dto.get("deepSleepSeconds")).or_else(|| json_opt_i32(outer.get("deepSleepSeconds")));
        let light = json_opt_i32(dto.get("lightSleepSeconds")).or_else(|| json_opt_i32(outer.get("lightSleepSeconds")));
        let rem = json_opt_i32(dto.get("remSleepSeconds")).or_else(|| json_opt_i32(outer.get("remSleepSeconds")));
        let awake = json_opt_i32(dto.get("awakeSleepSeconds")).or_else(|| json_opt_i32(outer.get("awakeSleepSeconds")));

        let sleep_start = format_garmin_local_timestamp(dto.get("sleepStartTimestampLocal"))
            .or_else(|| format_garmin_local_timestamp(outer.get("sleepStartTimestampLocal")))
            .or_else(|| format_garmin_gmt_to_local_timestamp(dto.get("sleepStartTimestampGMT")))
            .or_else(|| format_garmin_gmt_to_local_timestamp(outer.get("sleepStartTimestampGMT")));
        let sleep_end = format_garmin_local_timestamp(dto.get("sleepEndTimestampLocal"))
            .or_else(|| format_garmin_local_timestamp(outer.get("sleepEndTimestampLocal")))
            .or_else(|| format_garmin_gmt_to_local_timestamp(dto.get("sleepEndTimestampGMT")))
            .or_else(|| format_garmin_gmt_to_local_timestamp(outer.get("sleepEndTimestampGMT")));

        let sleep_need_min = json_opt_i32(dto.pointer("/sleepNeed/actual"))
            .or_else(|| json_opt_i32(outer.pointer("/sleepNeed/actual")));
        let sleep_baseline_min = json_opt_i32(dto.pointer("/sleepNeed/baseline"))
            .or_else(|| json_opt_i32(outer.pointer("/sleepNeed/baseline")));
        let awake_count = json_opt_i32(dto.get("awakeCount"))
            .or_else(|| json_opt_i32(outer.get("awakeCount")));
        let avg_hr = json_opt_f64(dto.get("avgHeartRate"))
            .or_else(|| json_opt_f64(outer.get("avgHeartRate")));
        let sleep_stress = json_opt_f64(dto.get("avgSleepStress"))
            .or_else(|| json_opt_f64(outer.get("avgSleepStress")));
        let resp_avg = json_opt_f64(dto.get("averageRespirationValue"))
            .or_else(|| json_opt_f64(outer.get("averageRespirationValue")));
        let resp_low = json_opt_f64(dto.get("lowestRespirationValue"))
            .or_else(|| json_opt_f64(outer.get("lowestRespirationValue")));
        let resp_high = json_opt_f64(dto.get("highestRespirationValue"))
            .or_else(|| json_opt_f64(outer.get("highestRespirationValue")));
        let quality = json_opt_nonempty_str(dto.pointer("/sleepScores/overall/qualifierKey"))
            .or_else(|| json_opt_nonempty_str(outer.pointer("/sleepScores/overall/qualifierKey")));

        let entry = days_map.entry(date.clone()).or_insert_with(|| empty_day(&date));
        // Guard against shorter naps or partial records overwriting the main night's sleep
        if let Some(existing_sec) = entry.sleep_seconds.filter(|&s| s > sleep_sec) {
            let _ = existing_sec;
            if entry.sleep_score.is_none() {
                entry.sleep_score = score;
            }
            continue;
        }

        entry.sleep_seconds = Some(sleep_sec);
        entry.sleep_duration_sec = Some(sleep_sec);
        if score.is_some() {
            entry.sleep_score = score;
        }
        if sleep_start.is_some() {
            entry.sleep_start = sleep_start;
        }
        if sleep_end.is_some() {
            entry.sleep_end = sleep_end;
        }
        if deep.is_some() {
            entry.sleep_deep_sec = deep;
        }
        if light.is_some() {
            entry.sleep_light_sec = light;
        }
        if rem.is_some() {
            entry.sleep_rem_sec = rem;
        }
        if awake.is_some() {
            entry.sleep_awake_sec = awake;
        }
        if sleep_need_min.is_some() {
            entry.sleep_need_minutes = sleep_need_min;
        }
        if sleep_baseline_min.is_some() {
            entry.sleep_baseline_minutes = sleep_baseline_min;
        }
        if awake_count.is_some() {
            entry.sleep_awake_count = awake_count;
        }
        if avg_hr.is_some() {
            entry.sleep_avg_hr = avg_hr;
        }
        if sleep_stress.is_some() {
            entry.sleep_stress = sleep_stress;
        }
        if resp_avg.is_some() {
            entry.sleep_respiration_avg = resp_avg;
        }
        if resp_low.is_some() {
            entry.sleep_respiration_low = resp_low;
        }
        if resp_high.is_some() {
            entry.sleep_respiration_high = resp_high;
        }
        if quality.is_some() {
            entry.sleep_quality = quality;
        }
    }
}

pub fn parse_hrv_range_json(bytes: &[u8], days_map: &mut HashMap<String, DayRecord>) {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return;
    };
    let items: &[serde_json::Value] = if let Some(arr) = val.get("hrvSummaries").and_then(|v| v.as_array()) {
        arr.as_slice()
    } else if let Some(arr) = val.as_array() {
        arr.as_slice()
    } else {
        return;
    };

    for h in items {
        let Some(date) = json_opt_nonempty_str(h.get("calendarDate")) else {
            continue;
        };
        let entry = days_map.entry(date.clone()).or_insert_with(|| empty_day(&date));
        if let Some(v) = json_opt_i32(h.get("lastNightAvg")) {
            entry.hrv_last_night = Some(v);
        }
        if let Some(v) = json_opt_i32(h.get("lastNight5MinHigh")) {
            entry.hrv_last_night_5min_high = Some(v);
        }
        if let Some(v) = json_opt_i32(h.get("weeklyAvg")) {
            entry.hrv_weekly_avg = Some(v);
        }
        if let Some(status) = json_opt_nonempty_str(h.get("status")) {
            entry.hrv_status = Some(status);
        }
        if let Some(baseline) = h.get("baseline") {
            if let Some(low) = json_opt_i32(baseline.get("balancedLow")) {
                entry.hrv_baseline_low = Some(low);
            }
            if let Some(high) = json_opt_i32(baseline.get("balancedUpper"))
                .or_else(|| json_opt_i32(baseline.get("balancedHigh")))
            {
                entry.hrv_baseline_high = Some(high);
            }
        }
    }
}

pub fn parse_hrv_night_json(date: &str, bytes: &[u8]) -> NightHrvDetail {
    let mut detail = NightHrvDetail {
        date: date.to_string(),
        ..Default::default()
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return detail;
    };
    if let Some(summary) = val.get("hrvSummary") {
        detail.last_night_avg = json_opt_i32(summary.get("lastNightAvg"));
        detail.last_night_5min_high = json_opt_i32(summary.get("lastNight5MinHigh"));
        if let Some(baseline) = summary.get("baseline") {
            detail.baseline_low = json_opt_i32(baseline.get("balancedLow"));
            detail.baseline_high = json_opt_i32(baseline.get("balancedUpper"))
                .or_else(|| json_opt_i32(baseline.get("balancedHigh")));
        }
    }
    if let Some(readings) = val.get("hrvReadings").and_then(|v| v.as_array()) {
        let mut parsed: Vec<NightHrvReading> = Vec::new();
        for r in readings {
            let Some(value_ms) = json_opt_f64(r.get("hrvValue")).filter(|&v| v > 0.0) else {
                continue;
            };
            let Some(raw_ts) = json_opt_nonempty_str(r.get("readingTimeGMT")) else {
                continue;
            };
            let prefix: String = raw_ts.chars().take(19).collect();
            let dt_utc = if let Ok(dt) = DateTime::parse_from_rfc3339(&raw_ts) {
                Some(dt.with_timezone(&Utc))
            } else if let Ok(ndt) = NaiveDateTime::parse_from_str(&prefix, "%Y-%m-%dT%H:%M:%S") {
                Some(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc))
            } else {
                None
            };
            let Some(dt) = dt_utc else {
                continue;
            };
            parsed.push(NightHrvReading {
                timestamp_iso: dt.with_timezone(&Local).format("%Y-%m-%dT%H:%M:%S").to_string(),
                timestamp_ms: dt.timestamp_millis(),
                value_ms,
            });
        }
        parsed.sort_by_key(|r| r.timestamp_ms);
        detail.readings = parsed;
    }
    detail
}

pub fn parse_steps_json(bytes: &[u8], days_map: &mut HashMap<String, DayRecord>) {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return;
    };
    let Some(items) = val.as_array() else {
        return;
    };
    for s in items {
        let Some(date) = json_opt_nonempty_str(s.get("calendarDate")) else {
            continue;
        };
        let entry = days_map.entry(date.clone()).or_insert_with(|| empty_day(&date));
        if let Some(steps) = json_opt_i32(s.get("totalSteps")) {
            entry.steps = Some(steps);
        }
        if let Some(goal) = json_opt_i32(s.get("stepGoal")) {
            entry.step_goal = Some(goal);
        }
    }
}

pub fn parse_body_battery_days_json(bytes: &[u8], days_map: &mut HashMap<String, DayRecord>) {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return;
    };
    let single_slice: [serde_json::Value; 1];
    let items: &[serde_json::Value] = if let Some(arr) = val.as_array() {
        arr.as_slice()
    } else if val.is_object() {
        single_slice = [val];
        &single_slice
    } else {
        return;
    };

    for item in items {
        let Some(date) = json_opt_nonempty_str(item.get("date"))
            .or_else(|| json_opt_nonempty_str(item.get("calendarDate")))
        else {
            continue;
        };
        let entry = days_map.entry(date.clone()).or_insert_with(|| empty_day(&date));

        if let Some(ch) = json_opt_i32(item.get("charged")).or_else(|| json_opt_i32(item.get("chargedValue"))) {
            entry.body_battery_charged = Some(ch);
        }
        if let Some(dr) = json_opt_i32(item.get("drained")).or_else(|| json_opt_i32(item.get("drainedValue"))) {
            entry.body_battery_drained = Some(dr);
        }

        let arr_opt = item
            .get("bodyBatteryValuesArray")
            .or_else(|| item.get("bodyBatteryValueArray"))
            .and_then(|v| v.as_array());
        if let Some(raw_points) = arr_opt {
            let mut points: Vec<BodyBatteryPoint> = Vec::new();
            for pair in raw_points {
                let Some(pair_arr) = pair.as_array() else {
                    continue;
                };
                if pair_arr.len() < 2 {
                    continue;
                }
                let Some(ts_raw) = json_opt_f64(pair_arr.first()) else {
                    continue;
                };
                let Some(lvl) = json_opt_i32(pair_arr.get(1)) else {
                    continue;
                };
                if !(0..=100).contains(&lvl) {
                    continue;
                }
                let ts_ms = if ts_raw > 10_000_000_000.0 {
                    ts_raw.round() as i64
                } else {
                    (ts_raw * 1000.0).round() as i64
                };
                points.push(BodyBatteryPoint {
                    timestamp_ms: ts_ms,
                    level: lvl,
                });
            }
            points.sort_by_key(|p| p.timestamp_ms);
            points.dedup_by_key(|p| p.timestamp_ms);
            if !points.is_empty() {
                if let Some(last) = points.last() {
                    entry.body_battery_latest = Some(last.level);
                }
                if let Some(pts_max) = points.iter().map(|p| p.level).max() {
                    entry.body_battery_high = Some(
                        entry
                            .body_battery_high
                            .map_or(pts_max, |cur| cur.max(pts_max)),
                    );
                }
                if let Some(pts_min) = points.iter().map(|p| p.level).min() {
                    entry.body_battery_low = Some(
                        entry
                            .body_battery_low
                            .map_or(pts_min, |cur| cur.min(pts_min)),
                    );
                }
                entry.body_battery_series = Some(points);
            }
        }
    }
}

fn empty_day(date: &str) -> DayRecord {
    DayRecord {
        date: date.to_string(),
        ..Default::default()
    }
}

fn normalize_optional_text(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ActivityMetadataUpdate {
    pub garmin_id: i64,
    pub name: Option<String>,
    pub garmin_notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivityDTO {
    activity_id: i64,
    activity_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    start_time_local: Option<String>,
    activity_type: Option<ActivityTypeDTO>,
    distance: Option<f64>,
    duration: Option<f64>,
    moving_duration: Option<f64>,
    elevation_gain: Option<f64>,
    #[serde(rename = "averageHR")]
    average_hr: Option<f64>,
    #[serde(rename = "maxHR")]
    max_hr: Option<f64>,
    average_running_cadence_in_steps_per_minute: Option<f64>,
    activity_training_load: Option<f64>,
    #[serde(default)]
    avg_power: Option<f64>,
    #[serde(default, rename = "isPR")]
    is_pr: Option<bool>,
    #[serde(default)]
    start_latitude: Option<f64>,
    #[serde(default)]
    start_longitude: Option<f64>,
    #[serde(default)]
    gear: Option<serde_json::Value>,
    #[serde(default, alias = "gearUuid")]
    gear_uuid: Option<String>,
    #[serde(default, alias = "gearName")]
    gear_name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SocialProfileDTO {
    id: Option<i64>,
    profile_id: Option<i64>,
    user_profile_pk: Option<i64>,
}

impl SocialProfileDTO {
    fn resolved_pk(&self) -> Option<i64> {
        self.user_profile_pk.or(self.profile_id).or(self.id)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GarminGearDTO {
    uuid: Option<String>,
    display_name: Option<String>,
    custom_make_model: Option<String>,
    gear_make_name: Option<String>,
    gear_model_name: Option<String>,
    gear_type_name: Option<String>,
    gear_status_name: Option<String>,
    maximum_meters: Option<f64>,
    date_begin: Option<String>,
}

impl GarminGearDTO {
    fn resolved_name(&self) -> Option<String> {
        for raw in [self.custom_make_model.as_deref(), self.display_name.as_deref()] {
            if let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) {
                return Some(s.to_string());
            }
        }
        let brand = self.gear_make_name.as_deref().map(str::trim).unwrap_or("");
        let model = self.gear_model_name.as_deref().map(str::trim).unwrap_or("");
        let combined = [brand, model]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if combined.is_empty() {
            None
        } else {
            Some(combined)
        }
    }

    fn is_footwear(&self) -> bool {
        let Some(kind) = self.gear_type_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            return true;
        };
        let lower = kind.to_ascii_lowercase();
        lower.contains("shoe") || lower.contains("foot") || lower.contains("run")
    }

    fn is_retired(&self) -> bool {
        self.gear_status_name
            .as_deref()
            .map(|s| s.trim().eq_ignore_ascii_case("RETIRED"))
            .unwrap_or(false)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GarminGearStatsDTO {
    total_distance: Option<f64>,
    total_activities: Option<i32>,
}

fn extract_activity_dto_gear(dto: &ActivityDTO) -> (Option<String>, Option<String>) {
    let raw_uuid = dto
        .gear_uuid
        .as_deref()
        .or_else(|| {
            dto.gear.as_ref().and_then(|g| {
                g.get("uuid")
                    .or_else(|| g.get("gearUuid"))
                    .and_then(|v| v.as_str())
            })
        });
    let uuid = raw_uuid
        .map(format_gear_uuid)
        .filter(|s| !normalize_gear_uuid(s).is_empty());

    let raw_name = dto
        .gear_name
        .as_deref()
        .or_else(|| {
            dto.gear.as_ref().and_then(|g| {
                g.get("customMakeModel")
                    .or_else(|| g.get("displayName"))
                    .or_else(|| g.get("name"))
                    .and_then(|v| v.as_str())
            })
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    (uuid, raw_name)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivityDetailDTO {
    activity_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default, rename = "metadataDTO")]
    metadata_dto: Option<serde_json::Value>,
    #[serde(default, rename = "summaryDTO")]
    summary_dto: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivityTypeDTO {
    type_key: Option<String>,
}

// MARK: - .fit Track Decoding, Splits, Cardiac Decoupling & Guardrail Audit

fn value_as_f64(val: &fitparser::Value) -> Option<f64> {
    match val {
        fitparser::Value::Float32(v) => Some(*v as f64),
        fitparser::Value::Float64(v) => Some(*v),
        fitparser::Value::Byte(v) => Some(*v as f64),
        fitparser::Value::Enum(v) => Some(*v as f64),
        fitparser::Value::SInt8(v) => Some(*v as f64),
        fitparser::Value::UInt8(v) | fitparser::Value::UInt8z(v) => Some(*v as f64),
        fitparser::Value::SInt16(v) => Some(*v as f64),
        fitparser::Value::UInt16(v) | fitparser::Value::UInt16z(v) => Some(*v as f64),
        fitparser::Value::SInt32(v) => Some(*v as f64),
        fitparser::Value::UInt32(v) | fitparser::Value::UInt32z(v) => Some(*v as f64),
        fitparser::Value::SInt64(v) => Some(*v as f64),
        fitparser::Value::UInt64(v) | fitparser::Value::UInt64z(v) => Some(*v as f64),
        _ => None,
    }
}

fn is_external_tempe_device_info(msg: &fitparser::FitDataRecord) -> bool {
    let mut is_local = false;
    let mut has_env_type = false;
    let mut has_tempe_product = false;

    for field in msg.fields() {
        let name = field.name();
        let val = field.value();
        match name {
            "source_type" => {
                if let fitparser::Value::String(s) = val {
                    if s.eq_ignore_ascii_case("local") {
                        is_local = true;
                    }
                } else if value_as_f64(val) == Some(5.0) {
                    is_local = true;
                }
            }
            "device_type" | "antplus_device_type" | "ble_device_type" => {
                if let fitparser::Value::String(s) = val {
                    let lower = s.to_lowercase();
                    if lower.contains("env_sensor")
                        || lower.contains("environment_sensor")
                        || lower == "tempe"
                    {
                        has_env_type = true;
                    }
                } else if value_as_f64(val) == Some(25.0) {
                    has_env_type = true;
                }
            }
            "garmin_product" | "product" => {
                if let fitparser::Value::String(s) = val {
                    if s.eq_ignore_ascii_case("tempe") {
                        has_tempe_product = true;
                    }
                } else if value_as_f64(val) == Some(1570.0) {
                    has_tempe_product = true;
                }
            }
            _ => {}
        }
    }

    (has_env_type && !is_local) || has_tempe_product
}

fn value_as_string_lossy(val: &fitparser::Value) -> Option<String> {
    match val {
        fitparser::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_lowercase())
            }
        }
        _ => None,
    }
}

fn parse_fit_sport_name(val: &fitparser::Value) -> Option<String> {
    if let Some(s) = value_as_string_lossy(val) {
        return Some(s);
    }
    match value_as_f64(val).map(|v| v.round() as i64) {
        Some(0) => Some("generic".to_string()),
        Some(1) => Some("running".to_string()),
        Some(2) => Some("cycling".to_string()),
        Some(3) => Some("transition".to_string()),
        Some(4) => Some("fitness_equipment".to_string()),
        Some(5) => Some("swimming".to_string()),
        Some(10) => Some("training".to_string()),
        Some(11) => Some("walking".to_string()),
        Some(15) => Some("rowing".to_string()),
        Some(17) => Some("hiking".to_string()),
        Some(18) => Some("multisport".to_string()),
        Some(37) => Some("stand_up_paddleboarding".to_string()),
        Some(38) => Some("surfing".to_string()),
        Some(41) => Some("kayaking".to_string()),
        _ => None,
    }
}

fn parse_fit_sub_sport_name(val: &fitparser::Value) -> Option<String> {
    if let Some(s) = value_as_string_lossy(val) {
        return Some(s);
    }
    match value_as_f64(val).map(|v| v.round() as i64) {
        Some(0) => Some("generic".to_string()),
        Some(1) => Some("treadmill".to_string()),
        Some(3) => Some("trail".to_string()),
        Some(4) => Some("track".to_string()),
        Some(5) => Some("spin".to_string()),
        Some(6) => Some("indoor_cycling".to_string()),
        Some(7) => Some("road".to_string()),
        Some(8) => Some("mountain".to_string()),
        Some(14) => Some("indoor_rowing".to_string()),
        Some(17) => Some("lap_swimming".to_string()),
        Some(18) => Some("open_water".to_string()),
        Some(20) => Some("strength_training".to_string()),
        Some(26) => Some("cardio_training".to_string()),
        Some(43) => Some("yoga".to_string()),
        Some(44) => Some("pilates".to_string()),
        Some(46) => Some("gravel_cycling".to_string()),
        Some(58) => Some("virtual_activity".to_string()),
        Some(62) => Some("hiit".to_string()),
        _ => None,
    }
}

fn parse_swim_stroke_name(val: &fitparser::Value) -> Option<String> {
    if let Some(s) = value_as_string_lossy(val) {
        return Some(s);
    }
    match value_as_f64(val).map(|v| v.round() as i64) {
        Some(0) => Some("freestyle".to_string()),
        Some(1) => Some("backstroke".to_string()),
        Some(2) => Some("breaststroke".to_string()),
        Some(3) => Some("butterfly".to_string()),
        Some(4) => Some("drill".to_string()),
        Some(5) => Some("mixed".to_string()),
        Some(6) => Some("im".to_string()),
        _ => None,
    }
}

fn parse_length_type_active(val: &fitparser::Value) -> Option<bool> {
    if let Some(s) = value_as_string_lossy(val) {
        if s.contains("active") {
            return Some(true);
        }
        if s.contains("idle") || s.contains("rest") {
            return Some(false);
        }
    }
    match value_as_f64(val).map(|v| v.round() as i64) {
        Some(1) => Some(true),
        Some(0) => Some(false),
        _ => None,
    }
}

fn round1_opt(v: f64) -> f64 {
    let r = (v * 10.0).round() / 10.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn median_f64(values: &[f64]) -> Option<f64> {
    let mut clean: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if clean.is_empty() {
        return None;
    }
    clean.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = clean.len();
    if n % 2 == 1 {
        Some(clean[n / 2])
    } else {
        Some((clean[n / 2 - 1] + clean[n / 2]) / 2.0)
    }
}

fn mark_swim_length_outliers(swim_lengths: &mut [SwimLength]) {
    let active_durs: Vec<f64> = swim_lengths
        .iter()
        .filter(|l| l.is_active)
        .map(|l| if l.timer_sec > 0.0 { l.timer_sec } else { l.elapsed_sec })
        .filter(|&d| d > 0.0)
        .collect();
    if active_durs.len() < 5 {
        return;
    }
    let Some(med) = median_f64(&active_durs).filter(|&m| m > 0.0) else {
        return;
    };
    let upper = med * 1.85;
    let lower = med * 0.45;
    for l in swim_lengths.iter_mut() {
        if !l.is_active {
            l.is_outlier = false;
            continue;
        }
        let d = if l.timer_sec > 0.0 { l.timer_sec } else { l.elapsed_sec };
        l.is_outlier = d > upper || d < lower;
    }
}

fn value_as_f64_list(val: &fitparser::Value) -> Vec<f64> {
    match val {
        fitparser::Value::Array(items) => items.iter().filter_map(value_as_f64).collect(),
        other => value_as_f64(other).into_iter().collect(),
    }
}

fn build_swim_summary(
    pool_length_m: Option<f64>,
    pool_length_unit: Option<String>,
    swim_lengths: &[SwimLength],
    laps: &[FitLap],
    points: &[FitTrackPoint],
    session_distance_m: Option<f64>,
    session_timer_sec: Option<f64>,
    session_elapsed_sec: Option<f64>,
    session_avg_stroke_count: Option<f64>,
    session_avg_cadence: Option<f64>,
    session_swim_stroke: Option<&str>,
    session_avg_hr: Option<f64>,
    session_max_hr: Option<f64>,
) -> SwimSummary {
    let total_lengths = swim_lengths.len();
    let active_lens: Vec<&SwimLength> = swim_lengths.iter().filter(|l| l.is_active).collect();
    let rest_lens: Vec<&SwimLength> = swim_lengths.iter().filter(|l| !l.is_active).collect();

    let mut active_time_sec: f64 = active_lens
        .iter()
        .map(|l| if l.timer_sec > 0.0 { l.timer_sec } else { l.elapsed_sec })
        .sum();
    let rest_time_sec_raw: f64 = rest_lens
        .iter()
        .map(|l| if l.elapsed_sec > 0.0 { l.elapsed_sec } else { l.timer_sec })
        .sum();
    let mut active_distance_m: f64 = active_lens.iter().map(|l| l.distance_m).sum();

    if active_time_sec <= 0.0 {
        active_time_sec = session_timer_sec
            .or(session_elapsed_sec)
            .unwrap_or_else(|| laps.iter().map(|l| l.moving_sec.max(l.elapsed_sec)).sum());
    }
    if active_distance_m <= 0.0 {
        active_distance_m = session_distance_m
            .unwrap_or_else(|| laps.iter().map(|l| l.distance_m).sum());
    }

    let length_paces: Vec<f64> = active_lens
        .iter()
        .filter_map(|l| l.pace_sec_per_100m.filter(|&p| p > 15.0 && p < 600.0))
        .collect();
    let non_outlier_paces: Vec<f64> = active_lens
        .iter()
        .filter(|l| !l.is_outlier)
        .filter_map(|l| l.pace_sec_per_100m.filter(|&p| p > 15.0 && p < 600.0))
        .collect();
    let lap_paces: Vec<f64> = laps
        .iter()
        .filter_map(|l| l.pace_sec_per_100m.filter(|&p| p > 15.0 && p < 600.0))
        .collect();

    let avg_pace_sec_per_100m = if active_distance_m > 0.0 && active_time_sec > 0.0 {
        Some(round1_opt(active_time_sec / (active_distance_m / 100.0)))
    } else if !length_paces.is_empty() {
        Some(round1_opt(
            length_paces.iter().sum::<f64>() / length_paces.len() as f64,
        ))
    } else {
        None
    };

    let median_pace_sec_per_100m = median_f64(&length_paces).map(round1_opt);

    let best_pace_sec_per_100m = if !non_outlier_paces.is_empty() {
        non_outlier_paces.iter().copied().reduce(f64::min).map(round1_opt)
    } else if !length_paces.is_empty() {
        length_paces.iter().copied().reduce(f64::min).map(round1_opt)
    } else if !lap_paces.is_empty() {
        lap_paces.iter().copied().reduce(f64::min).map(round1_opt)
    } else {
        None
    };

    let (first_half_pace_sec_per_100m, second_half_pace_sec_per_100m, pace_drift_sec_per_100m) =
        if active_lens.len() >= 2 {
            let mid = active_lens.len() / 2;
            let calc_half = |slice: &[&SwimLength]| -> Option<f64> {
                let d: f64 = slice.iter().map(|l| l.distance_m).sum();
                let t: f64 = slice
                    .iter()
                    .map(|l| if l.timer_sec > 0.0 { l.timer_sec } else { l.elapsed_sec })
                    .sum();
                if d > 0.0 && t > 0.0 {
                    Some(round1_opt(t / (d / 100.0)))
                } else {
                    None
                }
            };
            let p1 = calc_half(&active_lens[..mid]);
            let p2 = calc_half(&active_lens[mid..]);
            let drift = match (p1, p2) {
                (Some(a), Some(b)) => Some(round1_opt(b - a)),
                _ => None,
            };
            (p1, p2, drift)
        } else {
            let active_laps: Vec<&FitLap> = laps
                .iter()
                .filter(|l| l.distance_m > 0.0 && l.moving_sec > 0.0)
                .collect();
            if active_laps.len() >= 2 {
                let mid = active_laps.len() / 2;
                let calc_lap_half = |slice: &[&FitLap]| -> Option<f64> {
                    let d: f64 = slice.iter().map(|l| l.distance_m).sum();
                    let t: f64 = slice.iter().map(|l| l.moving_sec).sum();
                    if d > 0.0 && t > 0.0 {
                        Some(round1_opt(t / (d / 100.0)))
                    } else {
                        None
                    }
                };
                let p1 = calc_lap_half(&active_laps[..mid]);
                let p2 = calc_lap_half(&active_laps[mid..]);
                let drift = match (p1, p2) {
                    (Some(a), Some(b)) => Some(round1_opt(b - a)),
                    _ => None,
                };
                (p1, p2, drift)
            } else {
                (None, None, None)
            }
        };

    let all_swolfs: Vec<f64> = active_lens.iter().filter_map(|l| l.swolf).collect();
    let non_outlier_swolfs: Vec<f64> = active_lens
        .iter()
        .filter(|l| !l.is_outlier)
        .filter_map(|l| l.swolf)
        .collect();
    let avg_swolf = if !non_outlier_swolfs.is_empty() {
        Some(round1_opt(
            non_outlier_swolfs.iter().sum::<f64>() / non_outlier_swolfs.len() as f64,
        ))
    } else if !all_swolfs.is_empty() {
        Some(round1_opt(
            all_swolfs.iter().sum::<f64>() / all_swolfs.len() as f64,
        ))
    } else {
        let lap_swolfs: Vec<f64> = laps.iter().filter_map(|l| l.swolf).collect();
        if !lap_swolfs.is_empty() {
            Some(round1_opt(
                lap_swolfs.iter().sum::<f64>() / lap_swolfs.len() as f64,
            ))
        } else {
            None
        }
    };
    let median_swolf = median_f64(&all_swolfs).map(round1_opt);
    let outlier_lengths = active_lens.iter().filter(|l| l.is_outlier).count();

    let stroke_counts: Vec<f64> = active_lens
        .iter()
        .filter_map(|l| l.strokes.map(|s| s as f64))
        .collect();
    let avg_strokes_per_length = if !stroke_counts.is_empty() {
        Some(round1_opt(
            stroke_counts.iter().sum::<f64>() / stroke_counts.len() as f64,
        ))
    } else {
        session_avg_stroke_count.map(round1_opt)
    };

    let stroke_rates: Vec<f64> = active_lens
        .iter()
        .filter_map(|l| {
            l.avg_cadence_spm.or_else(|| {
                let t = if l.timer_sec > 0.0 { l.timer_sec } else { l.elapsed_sec };
                match (l.strokes, t > 0.0) {
                    (Some(s), true) if s > 0 => Some((s as f64 / t) * 60.0),
                    _ => None,
                }
            })
        })
        .collect();
    let avg_stroke_rate_spm = if !stroke_rates.is_empty() {
        Some(round1_opt(
            stroke_rates.iter().sum::<f64>() / stroke_rates.len() as f64,
        ))
    } else {
        let lap_cads: Vec<f64> = laps.iter().filter_map(|l| l.avg_cadence).collect();
        if !lap_cads.is_empty() {
            Some(round1_opt(
                lap_cads.iter().sum::<f64>() / lap_cads.len() as f64,
            ))
        } else {
            session_avg_cadence.map(round1_opt)
        }
    };

    let primary_stroke = if !active_lens.is_empty() {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for l in &active_lens {
            if let Some(ref st) = l.stroke_type {
                if st != "drill" {
                    *counts.entry(st.as_str()).or_insert(0) += 1;
                }
            }
        }
        counts
            .into_iter()
            .max_by_key(|(_, c)| *c)
            .map(|(s, _)| s.to_string())
            .or_else(|| session_swim_stroke.map(str::to_string))
    } else {
        session_swim_stroke.map(str::to_string)
    };

    let hrs: Vec<f64> = points.iter().filter_map(|p| p.heart_rate_bpm).collect();
    let avg_hr_bpm = if !hrs.is_empty() {
        Some(round1_opt(hrs.iter().sum::<f64>() / hrs.len() as f64))
    } else {
        session_avg_hr
    };
    let max_hr_bpm = if !hrs.is_empty() {
        hrs.iter().copied().reduce(f64::max)
    } else {
        session_max_hr
    };

    SwimSummary {
        pool_length_m,
        pool_length_unit,
        total_lengths,
        active_lengths: active_lens.len(),
        rest_lengths: rest_lens.len(),
        active_distance_m: round1_opt(active_distance_m),
        active_time_sec: round1_opt(active_time_sec),
        rest_time_sec: round1_opt(rest_time_sec_raw),
        avg_pace_sec_per_100m,
        median_pace_sec_per_100m,
        best_pace_sec_per_100m,
        first_half_pace_sec_per_100m,
        second_half_pace_sec_per_100m,
        pace_drift_sec_per_100m,
        avg_swolf,
        median_swolf,
        outlier_lengths,
        avg_strokes_per_length,
        avg_stroke_rate_spm,
        primary_stroke,
        avg_hr_bpm,
        max_hr_bpm,
    }
}

pub fn parse_fit_track(
    garmin_id: i64,
    bytes: &[u8],
    config: &AthleteConfig,
) -> Result<FitTrackAnalysis, String> {
    let records = fitparser::from_bytes(bytes).map_err(|e| format!("FIT parse error: {e}"))?;
    let mut temp_source = default_temp_source();
    let mut fit_sport: Option<String> = None;
    let mut fit_sub_sport: Option<String> = None;
    let mut raw_pool_length: Option<f64> = None;
    let mut pool_length_unit: Option<String> = None;
    let mut session_num_active_lengths: Option<u32> = None;
    let mut session_total_strokes: Option<u32> = None;
    let mut session_avg_stroke_count: Option<f64> = None;
    let mut session_avg_cadence: Option<f64> = None;
    let mut session_swim_stroke: Option<String> = None;
    let mut session_distance_m: Option<f64> = None;
    let mut session_elapsed_sec: Option<f64> = None;
    let mut session_timer_sec: Option<f64> = None;
    let mut session_avg_hr: Option<f64> = None;
    let mut session_max_hr: Option<f64> = None;
    let mut session_calories: Option<f64> = None;
    let mut aerobic_te: Option<f64> = None;
    let mut anaerobic_te: Option<f64> = None;
    let mut session_start_ts: Option<f64> = None;
    let mut earliest_ts: Option<f64> = None;
    let mut gear_uuids: Vec<String> = Vec::new();

    // Pass 1: inspect DeviceInfo, Gear (message 526), Session metadata, and earliest timestamp
    // (MesgNum::Hr is intentionally excluded here because Garmin buffers pre-session HR.)
    for msg in &records {
        match msg.kind() {
            fitparser::profile::MesgNum::Value(526) => {
                for field in msg.fields() {
                    if field.number() == 0 {
                        if let Some(uuid) = extract_gear_uuid_from_fit_value(field.value()) {
                            push_unique_gear_uuid(&mut gear_uuids, &uuid);
                        }
                    }
                }
            }
            fitparser::profile::MesgNum::DeviceInfo => {
                if is_external_tempe_device_info(msg) {
                    temp_source = "garmin_tempe_fit".to_string();
                }
            }
            fitparser::profile::MesgNum::Session => {
                for field in msg.fields() {
                    match field.name() {
                        "sport" => fit_sport = parse_fit_sport_name(field.value()),
                        "sub_sport" => fit_sub_sport = parse_fit_sub_sport_name(field.value()),
                        "pool_length" => raw_pool_length = value_as_f64(field.value()),
                        "pool_length_unit" => {
                            if let Some(s) = value_as_string_lossy(field.value()) {
                                pool_length_unit = Some(s);
                            } else if let Some(u) = value_as_f64(field.value()) {
                                pool_length_unit = Some(if u.round() as i64 == 1 {
                                    "statute".to_string()
                                } else {
                                    "metric".to_string()
                                });
                            }
                        }
                        "num_active_lengths" => {
                            session_num_active_lengths =
                                value_as_f64(field.value()).map(|v| v.max(0.0).round() as u32);
                        }
                        "total_strokes" | "total_cycles" => {
                            if session_total_strokes.is_none() {
                                session_total_strokes =
                                    value_as_f64(field.value()).map(|v| v.max(0.0).round() as u32);
                            }
                        }
                        "avg_stroke_count" => {
                            session_avg_stroke_count = value_as_f64(field.value());
                        }
                        "avg_cadence" | "avg_swimming_cadence" => {
                            if session_avg_cadence.is_none() {
                                session_avg_cadence = value_as_f64(field.value());
                            }
                        }
                        "swim_stroke" => {
                            session_swim_stroke = parse_swim_stroke_name(field.value());
                        }
                        "total_distance" => session_distance_m = value_as_f64(field.value()),
                        "total_elapsed_time" => session_elapsed_sec = value_as_f64(field.value()),
                        "total_timer_time" => session_timer_sec = value_as_f64(field.value()),
                        "avg_heart_rate" => session_avg_hr = value_as_f64(field.value()),
                        "max_heart_rate" => session_max_hr = value_as_f64(field.value()),
                        "total_calories" => session_calories = value_as_f64(field.value()),
                        "total_training_effect" => aerobic_te = value_as_f64(field.value()),
                        "total_anaerobic_training_effect" => {
                            anaerobic_te = value_as_f64(field.value());
                        }
                        "start_time" => {
                            if let fitparser::Value::Timestamp(dt) = field.value() {
                                let t = dt.timestamp() as f64;
                                session_start_ts = Some(session_start_ts.map_or(t, |e| e.min(t)));
                                earliest_ts = Some(earliest_ts.map_or(t, |e| e.min(t)));
                            }
                        }
                        _ => {}
                    }
                }
            }
            fitparser::profile::MesgNum::Record | fitparser::profile::MesgNum::Length => {
                for field in msg.fields() {
                    if matches!(field.name(), "timestamp" | "start_time") {
                        if let fitparser::Value::Timestamp(dt) = field.value() {
                            let t = dt.timestamp() as f64;
                            earliest_ts = Some(earliest_ts.map_or(t, |e| e.min(t)));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if session_avg_stroke_count.is_none() {
        if let (Some(ts), Some(nal)) = (session_total_strokes, session_num_active_lengths) {
            if ts > 0 && nal > 0 {
                session_avg_stroke_count = Some(round1_opt(ts as f64 / nal as f64));
            }
        }
    }

    let pool_length_m = raw_pool_length
        .filter(|&v| v > 0.0)
        .map(|v| {
            let meters = if pool_length_unit.as_deref() == Some("statute") {
                v * 0.9144
            } else {
                v
            };
            (meters * 100.0).round() / 100.0
        })
        .or_else(|| {
            match (session_distance_m, session_num_active_lengths) {
                (Some(d), Some(n)) if d > 0.0 && n > 0 => Some(((d / n as f64) * 100.0).round() / 100.0),
                _ => None,
            }
        });

    let fit_family = if let Some(ref sub) = fit_sub_sport {
        let fam = classify_sport_family(sub);
        if fam != SportFamily::OtherCardio {
            fam
        } else {
            fit_sport
                .as_deref()
                .map(classify_sport_family)
                .unwrap_or(SportFamily::Running)
        }
    } else if let Some(ref sp) = fit_sport {
        classify_sport_family(sp)
    } else {
        SportFamily::Running
    };

    // Pass 2: extract 1Hz Records, Lengths, Laps, and fallback Hr messages
    let mut points = Vec::new();
    let mut laps = Vec::new();
    let mut swim_lengths = Vec::new();
    let mut hr_samples: Vec<(f64, f64)> = Vec::new();
    let mut hr_cursor_ts: Option<f64> = None;
    let mut last_hr_event_ts: Option<f64> = None;
    let mut base_ts = earliest_ts;
    let mut last_distance_m = 0.0_f64;
    let mut length_cursor_sec = 0.0_f64;

    for msg in records {
        if msg.kind() == fitparser::profile::MesgNum::Hr {
            let mut msg_ts: Option<f64> = None;
            let mut frac_ts: f64 = 0.0;
            let mut bpms: Vec<f64> = Vec::new();
            let mut evt_ts: Vec<f64> = Vec::new();
            for field in msg.fields() {
                match field.name() {
                    "timestamp" => {
                        if let fitparser::Value::Timestamp(dt) = field.value() {
                            msg_ts = Some(dt.timestamp() as f64);
                        }
                    }
                    "fractional_timestamp" => {
                        frac_ts = value_as_f64(field.value()).unwrap_or(0.0);
                    }
                    "filtered_bpm" => {
                        bpms = value_as_f64_list(field.value());
                    }
                    "event_timestamp" | "event_timestamp_12" => {
                        evt_ts = value_as_f64_list(field.value());
                    }
                    _ => {}
                }
            }
            if let Some(ts) = msg_ts {
                hr_cursor_ts = Some(ts + frac_ts);
            }
            let valid_bpms: Vec<f64> = bpms
                .into_iter()
                .filter(|&b| (30.0..=240.0).contains(&b))
                .collect();
            for (idx, bpm) in valid_bpms.into_iter().enumerate() {
                let mut advanced = false;
                if let Some(&ev) = evt_ts.get(idx).filter(|&&v| v > 0.0 && v.is_finite()) {
                    if let Some(prev_ev) = last_hr_event_ts {
                        let raw_dt = if ev >= prev_ev {
                            ev - prev_ev
                        } else if ev < 1024.0 && prev_ev < 1024.0 {
                            (1024.0 - prev_ev) + ev
                        } else {
                            -1.0
                        };
                        if (0.2..=30.0).contains(&raw_dt) {
                            if let Some(ref mut cur) = hr_cursor_ts {
                                *cur += raw_dt;
                                advanced = true;
                            }
                        }
                    }
                    last_hr_event_ts = Some(ev);
                }
                if !advanced && !(idx == 0 && msg_ts.is_some()) {
                    if let Some(ref mut cur) = hr_cursor_ts {
                        *cur += 1.0;
                    }
                }
                if let Some(cur) = hr_cursor_ts {
                    hr_samples.push((cur, bpm));
                }
            }
            continue;
        }
        if msg.kind() == fitparser::profile::MesgNum::Length {
            let mut start_ts: Option<f64> = None;
            let mut end_ts: Option<f64> = None;
            let mut elapsed_sec = 0.0;
            let mut timer_sec = 0.0;
            let mut strokes: Option<u32> = None;
            let mut stroke_type: Option<String> = None;
            let mut is_active_opt: Option<bool> = None;
            let mut avg_cadence_spm: Option<f64> = None;
            let mut avg_speed_mps: Option<f64> = None;

            for field in msg.fields() {
                match field.name() {
                    "start_time" => {
                        if let fitparser::Value::Timestamp(dt) = field.value() {
                            start_ts = Some(dt.timestamp() as f64);
                        }
                    }
                    "timestamp" => {
                        if let fitparser::Value::Timestamp(dt) = field.value() {
                            end_ts = Some(dt.timestamp() as f64);
                        }
                    }
                    "total_elapsed_time" => elapsed_sec = value_as_f64(field.value()).unwrap_or(0.0),
                    "total_timer_time" => timer_sec = value_as_f64(field.value()).unwrap_or(0.0),
                    "total_strokes" => {
                        strokes = value_as_f64(field.value()).map(|v| v.max(0.0).round() as u32);
                    }
                    "swim_stroke" => stroke_type = parse_swim_stroke_name(field.value()),
                    "length_type" => is_active_opt = parse_length_type_active(field.value()),
                    "avg_swimming_cadence" => avg_cadence_spm = value_as_f64(field.value()),
                    "avg_speed" | "enhanced_avg_speed" => {
                        if avg_speed_mps.is_none() || field.name() == "enhanced_avg_speed" {
                            avg_speed_mps = value_as_f64(field.value());
                        }
                    }
                    _ => {}
                }
            }

            let eff_elapsed = if elapsed_sec > 0.0 { elapsed_sec } else { timer_sec };
            let eff_timer = if timer_sec > 0.0 { timer_sec } else { eff_elapsed };
            if eff_elapsed <= 0.0 && eff_timer <= 0.0 {
                continue;
            }
            let is_active = is_active_opt.unwrap_or_else(|| {
                strokes.map_or(false, |s| s > 0)
                    || avg_cadence_spm.map_or(false, |c| c > 0.0)
                    || stroke_type.is_some()
            });
            let start_time_sec = if let Some(st) = start_ts {
                let origin = *base_ts.get_or_insert(st);
                (st - origin).max(0.0)
            } else if let Some(et) = end_ts {
                let origin = *base_ts.get_or_insert((et - eff_elapsed).max(0.0));
                (et - eff_elapsed - origin).max(0.0)
            } else {
                length_cursor_sec
            };
            length_cursor_sec = (start_time_sec + eff_elapsed).max(length_cursor_sec);

            let dist_m = if is_active {
                pool_length_m
                    .or_else(|| {
                        avg_speed_mps
                            .filter(|&s| s > 0.1 && eff_timer > 0.0)
                            .map(|s| round1_opt(s * eff_timer))
                    })
                    .unwrap_or(0.0)
            } else {
                0.0
            };
            let pace_sec_per_100m = if is_active && dist_m > 0.0 && eff_timer > 0.0 {
                Some(round1_opt(eff_timer / (dist_m / 100.0)))
            } else {
                None
            };
            let swolf = if is_active {
                strokes.map(|s| round1_opt(eff_timer + s as f64))
            } else {
                None
            };

            swim_lengths.push(SwimLength {
                length_index: swim_lengths.len() + 1,
                start_time_sec: round1_opt(start_time_sec),
                elapsed_sec: round1_opt(eff_elapsed),
                timer_sec: round1_opt(eff_timer),
                is_active,
                distance_m: dist_m,
                strokes,
                stroke_type,
                avg_cadence_spm: avg_cadence_spm.map(round1_opt),
                pace_sec_per_100m,
                swolf,
                avg_hr_bpm: None,
                is_outlier: false,
            });
            continue;
        }
        if msg.kind() == fitparser::profile::MesgNum::Lap {
            let mut elapsed_sec = 0.0;
            let mut moving_sec = 0.0;
            let mut distance_m = 0.0;
            let mut avg_hr_bpm: Option<f64> = None;
            let mut max_hr_bpm: Option<f64> = None;
            let mut avg_power_w: Option<f64> = None;
            let mut avg_cadence: Option<f64> = None;
            let mut total_strokes: Option<u32> = None;
            let mut swim_stroke: Option<String> = None;
            let mut num_active_lengths: Option<u32> = None;
            for field in msg.fields() {
                match field.name() {
                    "total_elapsed_time" => elapsed_sec = value_as_f64(field.value()).unwrap_or(0.0),
                    "total_timer_time" => moving_sec = value_as_f64(field.value()).unwrap_or(0.0),
                    "total_distance" => distance_m = value_as_f64(field.value()).unwrap_or(0.0),
                    "avg_heart_rate" => avg_hr_bpm = value_as_f64(field.value()),
                    "max_heart_rate" => max_hr_bpm = value_as_f64(field.value()),
                    "avg_power" => avg_power_w = value_as_f64(field.value()),
                    "avg_cadence" | "avg_running_cadence" | "avg_swimming_cadence" => {
                        if avg_cadence.is_none() {
                            let raw = value_as_f64(field.value());
                            avg_cadence = if fit_family == SportFamily::Running {
                                raw.map(|c| c * 2.0)
                            } else {
                                raw
                            };
                        }
                    }
                    "total_strokes" | "total_cycles" => {
                        if total_strokes.is_none() {
                            total_strokes =
                                value_as_f64(field.value()).map(|v| v.max(0.0).round() as u32);
                        }
                    }
                    "swim_stroke" => swim_stroke = parse_swim_stroke_name(field.value()),
                    "num_active_lengths" => {
                        num_active_lengths =
                            value_as_f64(field.value()).map(|v| v.max(0.0).round() as u32);
                    }
                    _ => {}
                }
            }
            let eff_moving = if moving_sec > 0.0 { moving_sec } else { elapsed_sec };
            if elapsed_sec > 0.0 || moving_sec > 0.0 || distance_m > 0.0 {
                let pace_sec_per_100m =
                    if fit_family == SportFamily::Swimming && distance_m > 0.0 && eff_moving > 0.0 {
                        Some(round1_opt(eff_moving / (distance_m / 100.0)))
                    } else {
                        None
                    };
                let swolf = if fit_family == SportFamily::Swimming {
                    match (total_strokes, num_active_lengths) {
                        (Some(st), Some(nl)) if nl > 0 && eff_moving > 0.0 => {
                            Some(round1_opt((eff_moving + st as f64) / nl as f64))
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                laps.push(FitLap {
                    elapsed_sec,
                    moving_sec: eff_moving,
                    distance_m,
                    avg_hr_bpm,
                    max_hr_bpm,
                    avg_power_w,
                    avg_cadence,
                    total_strokes,
                    swim_stroke,
                    num_active_lengths,
                    pace_sec_per_100m,
                    swolf,
                });
            }
            continue;
        }
        if msg.kind() != fitparser::profile::MesgNum::Record {
            continue;
        }
        let mut ts_sec: Option<f64> = None;
        let mut distance_m: Option<f64> = None;
        let mut speed_mps: Option<f64> = None;
        let mut hr: Option<f64> = None;
        let mut cadence: Option<f64> = None;
        let mut altitude: Option<f64> = None;
        let mut power_w: Option<f64> = None;
        let mut gct_ms: Option<f64> = None;
        let mut stance_time_pct: Option<f64> = None;
        let mut vertical_oscillation_mm: Option<f64> = None;
        let mut vertical_ratio_pct: Option<f64> = None;
        let mut step_length_mm: Option<f64> = None;
        let mut stance_balance_left_pct: Option<f64> = None;
        let mut temperature_c: Option<f64> = None;
        let mut respiration_brpm: Option<f64> = None;
        let mut latitude_deg: Option<f64> = None;
        let mut longitude_deg: Option<f64> = None;
        let mut impact_load: Option<f64> = None;

        for field in msg.fields() {
            match field.name() {
                "timestamp" => {
                    if let fitparser::Value::Timestamp(dt) = field.value() {
                        ts_sec = Some(dt.timestamp() as f64);
                    }
                }
                "distance" => distance_m = value_as_f64(field.value()),
                "enhanced_speed" | "speed" => {
                    if speed_mps.is_none() || field.name() == "enhanced_speed" {
                        speed_mps = value_as_f64(field.value());
                    }
                }
                "heart_rate" => hr = value_as_f64(field.value()),
                "cadence" => {
                    let raw = value_as_f64(field.value());
                    cadence = if fit_family == SportFamily::Running {
                        raw.map(|c| c * 2.0)
                    } else {
                        raw
                    };
                }
                "enhanced_altitude" | "altitude" => {
                    if altitude.is_none() || field.name() == "enhanced_altitude" {
                        altitude = value_as_f64(field.value());
                    }
                }
                "power" => power_w = value_as_f64(field.value()),
                "stance_time" => gct_ms = value_as_f64(field.value()),
                "stance_time_percent" => stance_time_pct = value_as_f64(field.value()),
                "vertical_oscillation" => vertical_oscillation_mm = value_as_f64(field.value()),
                "vertical_ratio" => vertical_ratio_pct = value_as_f64(field.value()),
                "step_length" => step_length_mm = value_as_f64(field.value()),
                "stance_time_balance" => stance_balance_left_pct = value_as_f64(field.value()),
                "temperature" => temperature_c = value_as_f64(field.value()),
                "enhanced_respiration_rate" | "respiration_rate" => {
                    if respiration_brpm.is_none() || field.name() == "enhanced_respiration_rate" {
                        respiration_brpm = value_as_f64(field.value());
                    }
                }
                "position_lat" => {
                    latitude_deg = value_as_f64(field.value()).map(|v| v * (180.0 / 2_147_483_648.0));
                }
                "position_long" => {
                    longitude_deg = value_as_f64(field.value()).map(|v| v * (180.0 / 2_147_483_648.0));
                }
                "impact_load" => impact_load = value_as_f64(field.value()),
                _ => {}
            }
        }

        let has_sensor_sample = hr.is_some()
            || power_w.is_some()
            || cadence.is_some()
            || speed_mps.is_some();
        if distance_m.is_none() && !(ts_sec.is_some() && has_sensor_sample) {
            continue;
        }
        let dist = match distance_m {
            Some(d) => {
                last_distance_m = d;
                d
            }
            None => last_distance_m,
        };
        let abs_ts = ts_sec.unwrap_or(points.len() as f64);
        let origin = *base_ts.get_or_insert(abs_ts);
        let rel_ts = (abs_ts - origin).max(0.0);
        let spd = speed_mps.unwrap_or(0.0).max(0.0);
        let pace = if spd > 0.2 && fit_family != SportFamily::Swimming {
            Some(1000.0 / spd)
        } else {
            None
        };

        points.push(FitTrackPoint {
            timestamp_sec: rel_ts,
            time_sec: rel_ts,
            distance_m: dist,
            speed_mps: spd,
            pace_sec_per_km: pace,
            heart_rate_bpm: hr,
            cadence_spm: cadence,
            altitude_m: altitude,
            power_w,
            gct_ms,
            stance_time_pct,
            vertical_oscillation_mm,
            vertical_ratio_pct,
            step_length_mm,
            stance_balance_left_pct,
            temperature_c,
            respiration_brpm,
            latitude_deg,
            longitude_deg,
            impact_load,
        });
    }

    // Fallback HR extraction from MesgNum::Hr (e.g., HRM-Swim stored-and-forwarded beats)
    // ONLY used if MesgNum::Record yielded zero valid heart_rate_bpm samples.
    let has_record_hr = points
        .iter()
        .any(|p| p.heart_rate_bpm.map_or(false, |h| h > 30.0));
    if !has_record_hr && !hr_samples.is_empty() {
        let origin = session_start_ts
            .or(earliest_ts)
            .unwrap_or_else(|| hr_samples[0].0);
        let max_dur = session_elapsed_sec
            .or(session_timer_sec)
            .filter(|&d| d > 0.0)
            .unwrap_or(86_400.0);

        let mut per_sec: std::collections::BTreeMap<i64, (f64, usize)> =
            std::collections::BTreeMap::new();
        for (abs_ts, bpm) in &hr_samples {
            if *abs_ts >= origin - 5.0 && *abs_ts <= origin + max_dur + 5.0 {
                let sec = (*abs_ts - origin).max(0.0).round() as i64;
                let entry = per_sec.entry(sec).or_insert((0.0, 0));
                entry.0 += *bpm;
                entry.1 += 1;
            }
        }

        if !per_sec.is_empty() {
            if points.is_empty() {
                for (sec, (sum, cnt)) in per_sec {
                    let hr_bpm = round1_opt(sum / cnt as f64);
                    let t = sec as f64;
                    points.push(FitTrackPoint {
                        timestamp_sec: t,
                        time_sec: t,
                        distance_m: 0.0,
                        speed_mps: 0.0,
                        pace_sec_per_km: None,
                        heart_rate_bpm: Some(hr_bpm),
                        cadence_spm: None,
                        altitude_m: None,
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
                    });
                }
            } else {
                for pt in &mut points {
                    let sec = pt.timestamp_sec.round() as i64;
                    let matched = per_sec
                        .get(&sec)
                        .or_else(|| per_sec.get(&(sec - 1)))
                        .or_else(|| per_sec.get(&(sec + 1)));
                    if let Some(&(sum, cnt)) = matched {
                        pt.heart_rate_bpm = Some(round1_opt(sum / cnt as f64));
                    }
                }
            }
        }
    }

    if session_swim_stroke.is_none() {
        session_swim_stroke = laps.iter().find_map(|l| l.swim_stroke.clone());
    }

    mark_swim_length_outliers(&mut swim_lengths);

    for len in &mut swim_lengths {
        let start = len.start_time_sec;
        let end = start + len.elapsed_sec;
        let hrs: Vec<f64> = points
            .iter()
            .filter(|p| p.timestamp_sec >= start - 0.5 && p.timestamp_sec <= end + 0.5)
            .filter_map(|p| p.heart_rate_bpm)
            .collect();
        if !hrs.is_empty() {
            len.avg_hr_bpm = Some(round1_opt(hrs.iter().sum::<f64>() / hrs.len() as f64));
        }
    }

    let swim_summary = if fit_family == SportFamily::Swimming
        || !swim_lengths.is_empty()
        || pool_length_m.is_some()
    {
        Some(build_swim_summary(
            pool_length_m,
            pool_length_unit,
            &swim_lengths,
            &laps,
            &points,
            session_distance_m,
            session_timer_sec,
            session_elapsed_sec,
            session_avg_stroke_count,
            session_avg_cadence,
            session_swim_stroke.as_deref(),
            session_avg_hr,
            session_max_hr,
        ))
    } else {
        None
    };

    let mut analysis = analyze_fit_points(garmin_id, points, config);
    if !matches!(fit_family, SportFamily::Swimming | SportFamily::Cycling) {
        analysis.compromised_run_audit = CompromisedRunAudit::compute(&laps);
        analysis.hyrox_dissection = dissect_hyrox_laps(&laps, false);
    }
    if fit_family != SportFamily::Running {
        analysis.decoupling_pct = None;
        if fit_family == SportFamily::Swimming {
            analysis.splits.clear();
        }
    }
    analysis.temp_source = temp_source.clone();
    analysis.fit_sport = fit_sport;
    analysis.fit_sub_sport = fit_sub_sport;
    analysis.swim_summary = swim_summary.clone();
    analysis.swim_lengths = swim_lengths;
    analysis.session_calories = session_calories;
    analysis.aerobic_te = aerobic_te;
    analysis.anaerobic_te = anaerobic_te;
    analysis.gear_uuid = gear_uuids.first().cloned();
    analysis.gear_uuids = gear_uuids;
    analysis.parser_version = 4;
    analysis.forensic_telemetry = Some(
        crate::forensic_extractor::extract_forensic_telemetry_sport_aware(
            &analysis.full_points,
            &laps,
            &temp_source,
            fit_family,
            swim_summary.as_ref(),
            config,
        ),
    );
    analysis.laps = laps;
    Ok(analysis)
}

/// Scans a local folder of `.fit` files to pre-fill onboarding telemetry baselines:
/// `detected_max_hr`, `detected_rhr_baseline`, `estimated_lthr`, and `weekly_km_est`.
pub fn probe_fit_folder(folder_path: &std::path::Path) -> Result<FitBaselineProbe, String> {
    if !folder_path.exists() || !folder_path.is_dir() {
        return Err(format!("Folder does not exist: {}", folder_path.display()));
    }
    let mut fit_paths: Vec<std::path::PathBuf> = std::fs::read_dir(folder_path)
        .map_err(|e| format!("Failed to read folder: {e}"))?
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| {
            p.extension()
                .and_then(|s| s.to_str())
                .map_or(false, |ext| ext.eq_ignore_ascii_case("fit"))
                && std::fs::symlink_metadata(p)
                    .map_or(false, |m| !m.file_type().is_symlink() && m.is_file())
        })
        .collect();
    fit_paths.sort();
    fit_paths.reverse();
    fit_paths.truncate(30);

    let mut max_hr_seen: Option<f64> = None;
    let mut min_hr_seen: Option<f64> = None;
    let mut total_dist_m = 0.0_f64;
    let mut min_ts: Option<i64> = None;
    let mut max_ts: Option<i64> = None;
    let mut scanned = 0usize;

    for path in &fit_paths {
        let Ok(bytes) = std::fs::read(path) else { continue };
        let Ok(records) = fitparser::from_bytes(&bytes) else { continue };
        scanned += 1;

        let mut session_dist = 0.0_f64;
        let mut rec_max_dist = 0.0_f64;
        for msg in records {
            if msg.kind() == fitparser::profile::MesgNum::Session {
                for field in msg.fields() {
                    match field.name() {
                        "total_distance" => {
                            if let Some(d) = value_as_f64(field.value()) {
                                session_dist = session_dist.max(d);
                            }
                        }
                        "max_heart_rate" => {
                            if let Some(hr) = value_as_f64(field.value()) {
                                if hr > 80.0 && hr < 230.0 {
                                    max_hr_seen = Some(max_hr_seen.map_or(hr, |m| m.max(hr)));
                                }
                            }
                        }
                        "min_heart_rate" => {
                            if let Some(hr) = value_as_f64(field.value()) {
                                if hr > 30.0 && hr < 120.0 {
                                    min_hr_seen = Some(min_hr_seen.map_or(hr, |m| m.min(hr)));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            } else if msg.kind() == fitparser::profile::MesgNum::Record {
                for field in msg.fields() {
                    match field.name() {
                        "heart_rate" => {
                            if let Some(hr) = value_as_f64(field.value()) {
                                if hr > 80.0 && hr < 230.0 {
                                    max_hr_seen = Some(max_hr_seen.map_or(hr, |m| m.max(hr)));
                                }
                            }
                        }
                        "distance" => {
                            if let Some(d) = value_as_f64(field.value()) {
                                rec_max_dist = rec_max_dist.max(d);
                            }
                        }
                        "timestamp" => {
                            if let fitparser::Value::Timestamp(dt) = field.value() {
                                let ts = dt.timestamp();
                                min_ts = Some(min_ts.map_or(ts, |m| m.min(ts)));
                                max_ts = Some(max_ts.map_or(ts, |m| m.max(ts)));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        total_dist_m += if session_dist > 0.0 { session_dist } else { rec_max_dist };
    }

    let detected_max_hr = max_hr_seen.map(|v| v.round() as i32);
    let estimated_lthr = max_hr_seen.map(|v| (v * 0.89).round() as i32);
    let detected_rhr_baseline = min_hr_seen.map(|v| v.round() as i32);
    let weekly_km_est = if total_dist_m > 0.0 {
        let span_days = match (min_ts, max_ts) {
            (Some(a), Some(b)) if b > a => ((b - a) as f64 / 86_400.0).max(7.0),
            _ => 28.0,
        };
        let weeks = (span_days / 7.0).max(1.0);
        Some(((total_dist_m / 1000.0) / weeks * 10.0).round() / 10.0)
    } else {
        None
    };

    Ok(FitBaselineProbe {
        scanned_files: scanned,
        detected_max_hr,
        detected_rhr_baseline,
        estimated_lthr,
        weekly_km_est,
    })
}

/// Classifies `.fit` laps into `Run`, `Station`, and `Roxzone` transitions and computes
/// clean running metrics (`clean_run_pace_sec_per_km`, `clean_aerobic_efficiency`) plus
/// HYROX compromised-run decay (`compromised_pace_decay_sec`) and recovery duration.
pub fn dissect_hyrox_laps(laps: &[FitLap], force_hyrox: bool) -> Option<HyroxDissection> {
    if laps.is_empty() {
        if force_hyrox {
            return Some(HyroxDissection {
                is_hyrox_sim: true,
                run_splits: Vec::new(),
                station_splits: Vec::new(),
                roxzone_transitions: Vec::new(),
                clean_run_pace_sec_per_km: None,
                clean_aerobic_efficiency: None,
                compromised_pace_decay_sec: None,
                station_hr_recovery_sec: None,
            });
        }
        return None;
    }

    let mut run_splits = Vec::new();
    let mut station_splits = Vec::new();
    let mut roxzone_transitions = Vec::new();
    let mut stationary_station_count = 0usize;
    let mut core_kinds = Vec::new();

    for (idx, lap) in laps.iter().enumerate() {
        let moving = if lap.moving_sec > 0.0 {
            lap.moving_sec
        } else {
            lap.elapsed_sec
        };
        if moving <= 0.0 {
            continue;
        }
        let pace = if lap.distance_m > 0.0 {
            Some(moving / (lap.distance_m / 1000.0))
        } else {
            None
        };

        let is_run = lap.distance_m >= 600.0 && pace.map_or(false, |p| p <= 600.0);
        let is_roxzone = !is_run
            && ((lap.distance_m > 0.0 && lap.distance_m < 350.0 && moving <= 75.0)
                || (lap.distance_m < 600.0 && moving <= 60.0));

        let kind = if is_run {
            LapKind::Run
        } else if is_roxzone {
            LapKind::Roxzone
        } else {
            LapKind::Station
        };

        let classified = ClassifiedLap {
            lap_index: idx + 1,
            kind,
            elapsed_sec: lap.elapsed_sec,
            moving_sec: moving,
            distance_m: lap.distance_m,
            pace_sec_per_km: pace.map(|p| (p * 10.0).round() / 10.0),
            avg_hr_bpm: lap.avg_hr_bpm,
        };

        match kind {
            LapKind::Run => {
                run_splits.push(classified);
                core_kinds.push(LapKind::Run);
            }
            LapKind::Station => {
                station_splits.push(classified);
                let speed_mps = lap.distance_m / moving;
                if lap.distance_m <= 80.0 && moving >= 60.0 && speed_mps <= 0.65 {
                    stationary_station_count += 1;
                    core_kinds.push(LapKind::Station);
                }
            }
            LapKind::Roxzone => roxzone_transitions.push(classified),
        }
    }

    let mut run_station_transitions = 0usize;
    for i in 1..core_kinds.len() {
        if core_kinds[i - 1] != core_kinds[i] {
            run_station_transitions += 1;
        }
    }

    let auto_detected =
        run_splits.len() >= 4 && stationary_station_count >= 4 && run_station_transitions >= 5;
    let is_hyrox_sim = force_hyrox || auto_detected;

    if !is_hyrox_sim {
        return None;
    }

    let r1 = |v: f64| (v * 10.0).round() / 10.0;
    let r3 = |v: f64| (v * 1000.0).round() / 1000.0;

    let total_run_m: f64 = run_splits.iter().map(|s| s.distance_m).sum();
    let total_run_sec: f64 = run_splits.iter().map(|s| s.moving_sec).sum();
    let clean_run_pace_sec_per_km = if total_run_m > 0.0 && total_run_sec > 0.0 {
        Some(r1(total_run_sec / (total_run_m / 1000.0)))
    } else {
        None
    };

    let run_hrs: Vec<f64> = run_splits.iter().filter_map(|s| s.avg_hr_bpm).collect();
    let clean_aerobic_efficiency = if total_run_m > 0.0 && total_run_sec > 0.0 && !run_hrs.is_empty() {
        let speed_m_per_min = total_run_m / (total_run_sec / 60.0);
        let avg_hr = run_hrs.iter().sum::<f64>() / run_hrs.len() as f64;
        if avg_hr > 0.0 {
            Some(r3(speed_m_per_min / avg_hr))
        } else {
            None
        }
    } else {
        None
    };

    // Compromised pace decay: Runs 5-8 avg pace minus Run 1 pace (or second-half avg minus Run 1 when < 6 runs)
    let compromised_pace_decay_sec = if run_splits.len() >= 2 {
        let run1_pace = run_splits[0].pace_sec_per_km;
        let late_slice = if run_splits.len() >= 6 {
            &run_splits[4..run_splits.len().min(8)]
        } else {
            &run_splits[run_splits.len() / 2..]
        };
        let late_m: f64 = late_slice.iter().map(|s| s.distance_m).sum();
        let late_s: f64 = late_slice.iter().map(|s| s.moving_sec).sum();
        if let Some(p1) = run1_pace {
            if late_m > 0.0 && late_s > 0.0 {
                let late_pace = late_s / (late_m / 1000.0);
                Some(r1(late_pace - p1))
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let station_hr_recovery_sec = if !roxzone_transitions.is_empty() {
        let avg = roxzone_transitions.iter().map(|s| s.moving_sec).sum::<f64>()
            / roxzone_transitions.len() as f64;
        Some(r1(avg))
    } else if !station_splits.is_empty() {
        let avg = station_splits.iter().map(|s| s.moving_sec).sum::<f64>()
            / station_splits.len() as f64;
        Some(r1(avg))
    } else {
        None
    };

    Some(HyroxDissection {
        is_hyrox_sim,
        run_splits,
        station_splits,
        roxzone_transitions,
        clean_run_pace_sec_per_km,
        clean_aerobic_efficiency,
        compromised_pace_decay_sec,
        station_hr_recovery_sec,
    })
}

pub fn analyze_fit_points(
    garmin_id: i64,
    full_points: Vec<FitTrackPoint>,
    config: &AthleteConfig,
) -> FitTrackAnalysis {
    let chart_points = downsample_points(&full_points, 240);
    let splits = compute_km_splits(&full_points);
    let decoupling_pct = compute_decoupling_pct(&full_points);

    let pace_floor = if config.medical.enforce_pace_floor {
        config.medical.min_pace_sec_per_km
    } else {
        None
    };
    let hr_ceiling = if config.medical.enforce_easy_hr_ceiling {
        config.medical.easy_hr_ceiling_bpm.or(config.specs.vt1_ceiling_bpm)
    } else {
        config.specs.vt1_ceiling_bpm
    };

    let total_split_km = splits.iter().map(|s| s.distance_m).sum::<f64>() / 1000.0;
    let total_split_climb = splits
        .iter()
        .map(|s| s.elevation_gain_m.max(0.0))
        .sum::<f64>();
    let vert_m_per_km = if total_split_km > 0.0 && total_split_climb > 0.0 {
        Some((total_split_climb / total_split_km.max(0.1) * 10.0).round() / 10.0)
    } else {
        None
    };
    let is_trail_or_hilly = vert_m_per_km.unwrap_or(0.0) >= 15.0;

    let mut pace_floor_violations = 0;
    let mut hr_ceiling_violations = 0;
    for s in &splits {
        if !is_trail_or_hilly {
            if let (Some(floor_sec), Some(pace_sec)) = (pace_floor, s.pace_sec_per_km) {
                if pace_sec < floor_sec as f64 {
                    pace_floor_violations += 1;
                }
            }
        }
        if let (Some(ceil_bpm), Some(avg_hr)) = (hr_ceiling, s.avg_hr_bpm) {
            if avg_hr > ceil_bpm as f64 {
                hr_ceiling_violations += 1;
            }
        }
    }

    let forensic_telemetry = Some(crate::forensic_extractor::extract_forensic_telemetry(
        &full_points,
        &[],
    ));

    FitTrackAnalysis {
        garmin_id,
        chart_points,
        full_points,
        splits,
        laps: Vec::new(),
        compromised_run_audit: None,
        hyrox_dissection: None,
        forensic_telemetry,
        temp_source: default_temp_source(),
        decoupling_pct,
        audit: FitGuardrailAudit {
            pace_floor_sec_per_km: pace_floor,
            easy_hr_ceiling_bpm: hr_ceiling,
            pace_floor_violations,
            hr_ceiling_violations,
            compliant: pace_floor_violations == 0 && hr_ceiling_violations == 0,
            is_trail_or_hilly,
            vert_m_per_km,
            pace_floor_exempt_reason: if is_trail_or_hilly && pace_floor.is_some() {
                Some("trail_or_hilly_elevation_profile".to_string())
            } else {
                None
            },
        },
        fit_sport: None,
        fit_sub_sport: None,
        swim_summary: None,
        swim_lengths: Vec::new(),
        session_calories: None,
        aerobic_te: None,
        anaerobic_te: None,
        gear_uuid: None,
        gear_uuids: Vec::new(),
        parser_version: 4,
    }
}

fn downsample_points(points: &[FitTrackPoint], max_points: usize) -> Vec<FitTrackPoint> {
    if points.len() <= max_points || max_points == 0 {
        return points.to_vec();
    }
    let step = (points.len() as f64 / max_points as f64).ceil() as usize;
    points.iter().step_by(step.max(1)).cloned().collect()
}

fn compute_km_splits(points: &[FitTrackPoint]) -> Vec<FitSplit> {
    if points.len() < 2 {
        return Vec::new();
    }
    let mut splits = Vec::new();
    let mut bucket_start = 0usize;
    let mut km_index = 1i32;

    for i in 1..points.len() {
        let target_m = (km_index as f64) * 1000.0;
        if points[i].distance_m >= target_m || i == points.len() - 1 {
            let slice = &points[bucket_start..=i];
            let d = (slice.last().unwrap().distance_m - slice.first().unwrap().distance_m).max(0.0);
            let t = (slice.last().unwrap().timestamp_sec - slice.first().unwrap().timestamp_sec).max(0.0);
            if d >= 100.0 && t > 0.0 {
                let pace = Some(t / (d / 1000.0));
                let hrs: Vec<f64> = slice.iter().filter_map(|p| p.heart_rate_bpm).collect();
                let cads: Vec<f64> = slice.iter().filter_map(|p| p.cadence_spm).collect();
                let avg_hr = if hrs.is_empty() { None } else { Some(hrs.iter().sum::<f64>() / hrs.len() as f64) };
                let avg_cad = if cads.is_empty() { None } else { Some(cads.iter().sum::<f64>() / cads.len() as f64) };
                let mut elev_gain = 0.0;
                for w in slice.windows(2) {
                    if let (Some(a0), Some(a1)) = (w[0].altitude_m, w[1].altitude_m) {
                        if a1 > a0 {
                            elev_gain += a1 - a0;
                        }
                    }
                }
                splits.push(FitSplit {
                    km_index,
                    distance_m: d,
                    duration_sec: t,
                    pace_sec_per_km: pace,
                    avg_hr_bpm: avg_hr,
                    avg_cadence_spm: avg_cad,
                    elevation_gain_m: elev_gain.rounded_1(),
                });
                km_index += 1;
                bucket_start = i;
            }
        }
    }
    splits
}

trait RoundExt {
    fn rounded_1(self) -> f64;
}
impl RoundExt for f64 {
    fn rounded_1(self) -> f64 {
        (self * 10.0).round() / 10.0
    }
}

pub fn compute_decoupling_pct(points: &[FitTrackPoint]) -> Option<f64> {
    let valid: Vec<f64> = points
        .iter()
        .filter_map(|p| {
            let hr = p.heart_rate_bpm?;
            if p.speed_mps > 0.3 && hr > 40.0 {
                Some(p.speed_mps / hr)
            } else {
                None
            }
        })
        .collect();
    if valid.len() < 4 {
        return None;
    }
    let mid = valid.len() / 2;
    let ef1 = valid[..mid].iter().sum::<f64>() / mid as f64;
    let ef2 = valid[mid..].iter().sum::<f64>() / (valid.len() - mid) as f64;
    if ef1 <= 0.0 {
        return None;
    }
    Some((((ef1 - ef2) / ef1) * 100.0).rounded_1())
}

/// Extracts a concise text summary from a user-uploaded `.fit` file (e.g., Garmin Stress/Lactate test)
/// so it can be attached to onboarding intake Coach prompts.
pub fn summarize_fit_file_for_intake(path: &std::path::Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Failed to read .fit file: {e}"))?;
    let records = fitparser::from_bytes(&bytes).map_err(|e| format!("FIT parse error: {e}"))?;

    let mut sport: Option<String> = None;
    let mut sub_sport: Option<String> = None;
    let mut total_dist_m: Option<f64> = None;
    let mut total_elapsed_s: Option<f64> = None;
    let mut avg_hr: Option<f64> = None;
    let mut max_hr: Option<f64> = None;
    let mut min_hr: Option<f64> = None;
    let mut threshold_hr: Option<f64> = None;
    let mut lactate_vals: Vec<String> = Vec::new();
    let mut lap_lines: Vec<String> = Vec::new();
    let mut record_hr_min: Option<f64> = None;
    let mut record_hr_max: Option<f64> = None;
    let mut record_count = 0usize;

    for msg in records {
        match msg.kind() {
            fitparser::profile::MesgNum::Session => {
                for field in msg.fields() {
                    match field.name() {
                        "sport" => sport = Some(format!("{:?}", field.value())),
                        "sub_sport" => sub_sport = Some(format!("{:?}", field.value())),
                        "total_distance" => total_dist_m = value_as_f64(field.value()),
                        "total_elapsed_time" | "total_timer_time" => {
                            if total_elapsed_s.is_none() || field.name() == "total_timer_time" {
                                total_elapsed_s = value_as_f64(field.value());
                            }
                        }
                        "avg_heart_rate" => avg_hr = value_as_f64(field.value()),
                        "max_heart_rate" => max_hr = value_as_f64(field.value()),
                        "min_heart_rate" => min_hr = value_as_f64(field.value()),
                        "threshold_heart_rate" | "functional_threshold_heart_rate" => {
                            threshold_hr = value_as_f64(field.value());
                        }
                        other if other.contains("lactate") => {
                            lactate_vals.push(format!("{other}: {:?}", field.value()));
                        }
                        _ => {}
                    }
                }
            }
            fitparser::profile::MesgNum::Lap => {
                let mut d = 0.0_f64;
                let mut t = 0.0_f64;
                let mut l_avg_hr: Option<f64> = None;
                let mut l_max_hr: Option<f64> = None;
                for field in msg.fields() {
                    match field.name() {
                        "total_distance" => d = value_as_f64(field.value()).unwrap_or(0.0),
                        "total_timer_time" | "total_elapsed_time" => {
                            if t <= 0.0 || field.name() == "total_timer_time" {
                                t = value_as_f64(field.value()).unwrap_or(0.0);
                            }
                        }
                        "avg_heart_rate" => l_avg_hr = value_as_f64(field.value()),
                        "max_heart_rate" => l_max_hr = value_as_f64(field.value()),
                        other if other.contains("lactate") || other.contains("threshold") => {
                            lactate_vals.push(format!("lap#{} {other}: {:?}", lap_lines.len() + 1, field.value()));
                        }
                        _ => {}
                    }
                }
                if lap_lines.len() < 16 && (t > 0.0 || d > 0.0 || l_avg_hr.is_some()) {
                    lap_lines.push(format!(
                        "  - Lap {}: {:.0}s, {:.2} km, avg HR {}, max HR {}",
                        lap_lines.len() + 1,
                        t,
                        d / 1000.0,
                        l_avg_hr.map_or("–".to_string(), |v| format!("{:.0}", v)),
                        l_max_hr.map_or("–".to_string(), |v| format!("{:.0}", v)),
                    ));
                }
            }
            fitparser::profile::MesgNum::Record => {
                record_count += 1;
                for field in msg.fields() {
                    if field.name() == "heart_rate" {
                        if let Some(hr) = value_as_f64(field.value()).filter(|&h| h > 30.0 && h < 235.0) {
                            record_hr_min = Some(record_hr_min.map_or(hr, |m| m.min(hr)));
                            record_hr_max = Some(record_hr_max.map_or(hr, |m| m.max(hr)));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("uploaded.fit");
    let mut out = vec![
        format!("File: {file_name} (records: {record_count}, laps: {})", lap_lines.len()),
        format!(
            "Sport: {} / {}",
            sport.as_deref().unwrap_or("unknown"),
            sub_sport.as_deref().unwrap_or("generic")
        ),
    ];
    if let Some(d) = total_dist_m {
        out.push(format!("Distance: {:.2} km", d / 1000.0));
    }
    if let Some(t) = total_elapsed_s {
        out.push(format!("Duration: {:.0} s ({:.1} min)", t, t / 60.0));
    }
    let eff_max = max_hr.or(record_hr_max);
    let eff_min = min_hr.or(record_hr_min);
    out.push(format!(
        "HR: avg {} bpm, max {} bpm, min {} bpm",
        avg_hr.map_or("–".to_string(), |v| format!("{v:.0}")),
        eff_max.map_or("–".to_string(), |v| format!("{v:.0}")),
        eff_min.map_or("–".to_string(), |v| format!("{v:.0}")),
    ));
    if let Some(thr) = threshold_hr {
        out.push(format!("FIT threshold_heart_rate: {thr:.0} bpm"));
    }
    if !lactate_vals.is_empty() {
        out.push(format!("Lactate/threshold fields: {}", lactate_vals.join("; ")));
    }
    if !lap_lines.is_empty() {
        out.push("Lap breakdown:".to_string());
        out.extend(lap_lines);
    }
    Ok(out.join("\n"))
}


#[cfg(test)]
mod tests {
    use super::*;

    fn fit_crc(bytes: &[u8]) -> u16 {
        const TABLE: [u16; 16] = [
            0x0000, 0xCC01, 0xD801, 0x1400, 0xF001, 0x3C00, 0x2800, 0xE401, 0xA001, 0x6C00, 0x7800,
            0xB401, 0x5000, 0x9C01, 0x8801, 0x4400,
        ];
        let mut crc = 0u16;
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

    fn build_synthetic_fit_with_gear_mesg(base_type: u8, field_bytes: &[u8]) -> Vec<u8> {
        let mut data = Vec::new();
        // Definition message (local 0): global message 526 (LE: 0x0E, 0x02), 1 field (num=0, size, base_type)
        data.push(0x40); // definition message, local mesg 0, little-endian
        data.push(0x00); // reserved
        data.push(0x00); // little-endian
        data.extend_from_slice(&526u16.to_le_bytes());
        data.push(1); // 1 field
        data.push(0); // field def num 0
        data.push(field_bytes.len() as u8);
        data.push(base_type);

        // Data message (local 0)
        data.push(0x00);
        data.extend_from_slice(field_bytes);

        let data_size = data.len() as u32;
        let mut header = Vec::with_capacity(14);
        header.push(14); // header size
        header.push(0x20); // protocol 2.0
        header.extend_from_slice(&2100u16.to_le_bytes()); // profile version
        header.extend_from_slice(&data_size.to_le_bytes());
        header.extend_from_slice(b".FIT");
        let h_crc = fit_crc(&header);
        header.extend_from_slice(&h_crc.to_le_bytes());

        let d_crc = fit_crc(&data);
        let mut out = Vec::with_capacity(header.len() + data.len() + 2);
        out.extend_from_slice(&header);
        out.extend_from_slice(&data);
        out.extend_from_slice(&d_crc.to_le_bytes());
        out
    }

    #[test]
    fn fit_message_526_decodes_raw_16_byte_and_utf8_uuid_and_normalizes() {
        assert_eq!(
            normalize_gear_uuid("  550E8400-E29B-41D4-A716-446655440000 "),
            "550e8400e29b41d4a716446655440000"
        );
        assert_eq!(normalize_gear_uuid("none"), "");
        assert_eq!(normalize_gear_uuid("NULL"), "");
        assert_eq!(
            format_gear_uuid("550E8400E29B41D4A716446655440000"),
            "550e8400-e29b-41d4-a716-446655440000"
        );

        let cfg = AthleteConfig::default();

        // 1) Raw 16-byte UUID array (FIT base type 0x0D = byte)
        let raw_uuid: [u8; 16] = [
            0x55, 0x0E, 0x84, 0x00, 0xE2, 0x9B, 0x41, 0xD4, 0xA7, 0x16, 0x44, 0x66, 0x55, 0x44,
            0x00, 0x01,
        ];
        let fit_raw = build_synthetic_fit_with_gear_mesg(0x0D, &raw_uuid);
        let parsed_raw = parse_fit_track(101, &fit_raw, &cfg).expect("raw 16-byte FIT parses");
        assert_eq!(
            parsed_raw.gear_uuid.as_deref(),
            Some("550e8400-e29b-41d4-a716-446655440001")
        );
        assert_eq!(
            parsed_raw.gear_uuids,
            vec!["550e8400-e29b-41d4-a716-446655440001".to_string()]
        );

        // 2) Null-terminated UTF-8 string (FIT base type 0x07 = string)
        let utf8_bytes = b"A1B2C3D4-E5F6-7890-ABCD-EF1234567890\0\0";
        let fit_str = build_synthetic_fit_with_gear_mesg(0x07, utf8_bytes);
        let parsed_str = parse_fit_track(102, &fit_str, &cfg).expect("UTF-8 FIT parses");
        assert_eq!(
            parsed_str.gear_uuid.as_deref(),
            Some("a1b2c3d4-e5f6-7890-abcd-ef1234567890")
        );
        assert_eq!(
            parsed_str.gear_uuids,
            vec!["a1b2c3d4-e5f6-7890-abcd-ef1234567890".to_string()]
        );
    }

    #[test]
    fn sanitize_http_error_body_redacts_html_504() {
        let html = "<!DOCTYPE html><html><head><title>504 Gateway Time-out</title></head><body><h1>504</h1></body></html>";
        assert_eq!(
            sanitize_http_error_body(504, html),
            "Garmin server temporarily unavailable (HTTP 504)"
        );
        assert_eq!(
            sanitize_http_error_body(500, "  <html>oops</html>"),
            "Garmin server temporarily unavailable (HTTP 500)"
        );
        assert_eq!(
            sanitize_http_error_body(400, "{\"error\":\"bad request\"}"),
            "{\"error\":\"bad request\"}"
        );
    }
}
