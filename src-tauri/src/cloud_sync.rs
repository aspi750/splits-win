use crate::storage::{CredentialStore, SharedStore};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Duration, Utc};
use md5::{Digest as _, Md5};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub const DRIVE_APPDATA_SCOPE: &str = "https://www.googleapis.com/auth/drive.appdata";
pub const API_KEYS_FILENAME: &str = "api_keys.json";
pub const DEFAULT_DESKTOP_GOOGLE_CLIENT_ID: &str =
    "973226741772-reh5493nsk5coku698les1c0jbpcrr0r.apps.googleusercontent.com";
pub const DEFAULT_ANDROID_DEBUG_GOOGLE_CLIENT_ID: &str =
    "973226741772-je4f4t8eq7ietfc2m8dtq1e8spj76nub.apps.googleusercontent.com";
pub const DEFAULT_ANDROID_RELEASE_GOOGLE_CLIENT_ID: &str =
    "973226741772-5he1o4j3fbmanaqe2p1bkfl9qhcrocl0.apps.googleusercontent.com";

#[cfg(all(target_os = "android", not(debug_assertions)))]
pub const DEFAULT_ANDROID_GOOGLE_CLIENT_ID: &str = DEFAULT_ANDROID_RELEASE_GOOGLE_CLIENT_ID;
#[cfg(not(all(target_os = "android", not(debug_assertions))))]
pub const DEFAULT_ANDROID_GOOGLE_CLIENT_ID: &str = DEFAULT_ANDROID_DEBUG_GOOGLE_CLIENT_ID;

fn non_empty_trimmed(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn default_desktop_google_client_secret() -> Option<String> {
    if let Some(secret) = non_empty_trimmed(option_env!("SPLITS_GOOGLE_DESKTOP_CLIENT_SECRET")) {
        return Some(secret);
    }
    let runtime = std::env::var("SPLITS_GOOGLE_DESKTOP_CLIENT_SECRET").ok();
    non_empty_trimmed(runtime.as_deref())
}

fn default_google_client_id() -> &'static str {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        DEFAULT_ANDROID_GOOGLE_CLIENT_ID
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        DEFAULT_DESKTOP_GOOGLE_CLIENT_ID
    }
}

pub fn resolve_desktop_oauth_client(
    override_id: &str,
    override_secret: Option<&str>,
    stored_id: Option<&str>,
    stored_secret: Option<&str>,
    default_secret: Option<String>,
) -> (String, Option<String>) {
    let trimmed_override_id = non_empty_trimmed(Some(override_id));
    let trimmed_stored_id = non_empty_trimmed(stored_id);
    let effective_id = trimmed_override_id
        .clone()
        .or_else(|| trimmed_stored_id.clone())
        .unwrap_or_else(|| DEFAULT_DESKTOP_GOOGLE_CLIENT_ID.to_string());

    let trimmed_override_secret = non_empty_trimmed(override_secret);
    let trimmed_stored_secret = non_empty_trimmed(stored_secret);
    let trimmed_default_secret = non_empty_trimmed(default_secret.as_deref());

    let effective_secret = if let Some(secret) = trimmed_override_secret {
        Some(secret)
    } else if (trimmed_override_id.is_none() || trimmed_stored_id.as_deref() == Some(effective_id.as_str()))
        && trimmed_stored_secret.is_some()
    {
        trimmed_stored_secret
    } else if effective_id == DEFAULT_DESKTOP_GOOGLE_CLIENT_ID {
        trimmed_default_secret
    } else {
        None
    };

    (effective_id, effective_secret)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncGovernance {
    RevisionJson,
    TimestampJson,
    MtimeFile,
}

pub const GOVERNANCE_WHITELIST: &[(&str, SyncGovernance, &str)] = &[
    ("plan.json", SyncGovernance::RevisionJson, "application/json"),
    (
        "gear_inventory.json",
        SyncGovernance::RevisionJson,
        "application/json",
    ),
    (
        "athlete_config.json",
        SyncGovernance::TimestampJson,
        "application/json",
    ),
    (
        "readiness_state.json",
        SyncGovernance::TimestampJson,
        "application/json",
    ),
    (
        "today_adapted_target.json",
        SyncGovernance::TimestampJson,
        "application/json",
    ),
    (
        "outcomes.json",
        SyncGovernance::TimestampJson,
        "application/json",
    ),
    ("COACH_PROFILE.md", SyncGovernance::MtimeFile, "text/markdown"),
    ("TRAINING_PLAN.md", SyncGovernance::MtimeFile, "text/markdown"),
    ("ASPI_Training_Log.txt", SyncGovernance::MtimeFile, "text/plain"),
    (
        "recent_forensics.json",
        SyncGovernance::MtimeFile,
        "application/json",
    ),
];

#[derive(Debug, Clone)]
pub struct GoogleDriveSyncEndpoints {
    pub auth_url: String,
    pub token_url: String,
    pub drive_api_base: String,
    pub drive_upload_base: String,
}

impl Default for GoogleDriveSyncEndpoints {
    fn default() -> Self {
        Self {
            auth_url: "https://accounts.google.com/o/oauth2/v2/auth".to_string(),
            token_url: "https://oauth2.googleapis.com/token".to_string(),
            drive_api_base: "https://www.googleapis.com/drive/v3".to_string(),
            drive_upload_base: "https://www.googleapis.com/upload/drive/v3".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CloudSyncReport {
    pub pulled: Vec<String>,
    pub pushed: Vec<String>,
    pub equal: Vec<String>,
    pub synced_at: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CloudApiKeysPayload {
    pub schema_version: u32,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub garmin_personal_api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gemini_api_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudSyncStatus {
    pub connected: bool,
    pub has_client_id: bool,
    pub client_id: Option<String>,
    pub has_client_secret: bool,
    pub sync_api_keys: bool,
    pub last_sync_at: Option<String>,
    pub last_report: Option<CloudSyncReport>,
}

static SYNC_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static LAST_REPORT: OnceLock<Mutex<Option<CloudSyncReport>>> = OnceLock::new();

fn last_report_cell() -> &'static Mutex<Option<CloudSyncReport>> {
    LAST_REPORT.get_or_init(|| Mutex::new(None))
}

struct InFlightGuard;

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        SYNC_IN_FLIGHT.store(false, Ordering::SeqCst);
    }
}

pub fn generate_code_verifier() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn code_challenge_s256(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

pub fn md5_hex(data: &[u8]) -> String {
    let digest = Md5::digest(data);
    let mut out = String::with_capacity(32);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub fn clear_cached_status() {
    if let Ok(mut guard) = last_report_cell().lock() {
        *guard = None;
    }
}

pub fn get_cloud_sync_status_at(creds_path: &Path) -> CloudSyncStatus {
    let creds = CredentialStore::read_google_drive_credentials_at(creds_path);
    let last_report = last_report_cell()
        .lock()
        .ok()
        .and_then(|g| g.clone());
    let last_sync_at = last_report.as_ref().map(|r| r.synced_at.clone());
    let effective_client_id = creds
        .client_id
        .clone()
        .unwrap_or_else(|| default_google_client_id().to_string());
    let has_effective_secret = creds.client_secret.is_some()
        || (effective_client_id == DEFAULT_DESKTOP_GOOGLE_CLIENT_ID
            && default_desktop_google_client_secret().is_some());
    CloudSyncStatus {
        connected: creds.refresh_token.is_some(),
        has_client_id: !effective_client_id.is_empty(),
        client_id: Some(effective_client_id),
        has_client_secret: has_effective_secret,
        sync_api_keys: CredentialStore::read_sync_api_keys_at(creds_path),
        last_sync_at,
        last_report,
    }
}

pub fn get_cloud_sync_status() -> CloudSyncStatus {
    get_cloud_sync_status_at(&CredentialStore::default_credentials_path())
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: Option<i64>,
    refresh_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TokenErrorResponse {
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DriveFileListResponse {
    files: Vec<DriveFile>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveFile {
    id: String,
    name: String,
    modified_time: Option<String>,
    md5_checksum: Option<String>,
    #[allow(dead_code)]
    size: Option<String>,
}

impl DriveFile {
    fn modified_at(&self) -> Option<DateTime<Utc>> {
        self.modified_time.as_deref().and_then(parse_iso8601_utc)
    }
}

pub async fn sign_in_desktop(client_id: &str, client_secret: Option<&str>) -> Result<(), String> {
    sign_in_desktop_at(
        client_id,
        client_secret,
        &CredentialStore::default_credentials_path(),
        &GoogleDriveSyncEndpoints::default(),
    )
    .await
}

pub async fn sign_in_desktop_at(
    client_id: &str,
    client_secret: Option<&str>,
    creds_path: &Path,
    endpoints: &GoogleDriveSyncEndpoints,
) -> Result<(), String> {
    let stored = CredentialStore::read_google_drive_credentials_at(creds_path);
    let (effective_id, effective_secret) = resolve_desktop_oauth_client(
        client_id,
        client_secret,
        stored.client_id.as_deref(),
        stored.client_secret.as_deref(),
        default_desktop_google_client_secret(),
    );
    if effective_id.is_empty() {
        return Err("Enter a Google OAuth Client ID before signing in.".to_string());
    }

    let explicit_id = non_empty_trimmed(Some(client_id));
    let explicit_secret = non_empty_trimmed(client_secret);
    let is_custom_id = explicit_id
        .as_deref()
        .is_some_and(|id| id != DEFAULT_DESKTOP_GOOGLE_CLIENT_ID);
    if is_custom_id || explicit_secret.is_some() {
        let secret_to_store = explicit_secret.as_deref().unwrap_or("");
        CredentialStore::save_google_drive_client_config_at(
            creds_path,
            &effective_id,
            Some(secret_to_store),
        )
        .map_err(|e| e.to_string())?;
    }

    let verifier = generate_code_verifier();
    let challenge = code_challenge_s256(&verifier);
    let expected_state = generate_code_verifier();

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("Failed to bind OAuth loopback listener: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Failed to read OAuth listener port: {e}"))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/oauth2/callback");

    let mut auth_url = url::Url::parse(&endpoints.auth_url)
        .map_err(|e| format!("Invalid Google OAuth auth URL: {e}"))?;
    auth_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &effective_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", DRIVE_APPDATA_SCOPE)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &expected_state);

    open_auth_browser(auth_url.as_str())?;

    let code = wait_for_loopback_code(&listener, &expected_state, std::time::Duration::from_secs(180)).await?;
    drop(listener);

    let client = reqwest::Client::new();
    let mut form_params: Vec<(&str, &str)> = vec![
        ("code", code.as_str()),
        ("client_id", effective_id.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
        ("grant_type", "authorization_code"),
        ("code_verifier", verifier.as_str()),
    ];
    if let Some(ref secret) = effective_secret {
        form_params.push(("client_secret", secret.as_str()));
    }

    let token = post_token_request(&client, &endpoints.token_url, &form_params).await?;
    let expiry = Utc::now() + Duration::seconds(token.expires_in.unwrap_or(3600));
    CredentialStore::save_google_drive_tokens_at(
        creds_path,
        token.refresh_token.as_deref(),
        &token.access_token,
        &expiry.to_rfc3339(),
    )
    .map_err(|e| e.to_string())?;

    Ok(())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn open_auth_browser(auth_url: &str) -> Result<(), String> {
    open::that(auth_url).map_err(|e| format!("Failed to open browser for Google sign-in: {e}"))
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn open_auth_browser(_auth_url: &str) -> Result<(), String> {
    Err("Desktop loopback OAuth is unavailable on mobile; use native mobile OAuth.".to_string())
}

// MARK: - Native Mobile OAuth 2.0 + PKCE (Deep Link)

struct PendingMobileOAuth {
    expected_state: String,
    sender: tokio::sync::oneshot::Sender<Result<String, String>>,
}

static PENDING_MOBILE_OAUTH: OnceLock<Mutex<Option<PendingMobileOAuth>>> = OnceLock::new();

fn pending_mobile_oauth_cell() -> &'static Mutex<Option<PendingMobileOAuth>> {
    PENDING_MOBILE_OAUTH.get_or_init(|| Mutex::new(None))
}

struct MobileOAuthCleanupGuard;

impl Drop for MobileOAuthCleanupGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = pending_mobile_oauth_cell().lock() {
            *guard = None;
        }
    }
}

pub fn reversed_client_id_scheme(client_id: &str) -> Result<String, String> {
    let trimmed = client_id.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace()) {
        return Err("Enter a valid Google OAuth Client ID.".to_string());
    }
    let segments: Vec<&str> = trimmed.split('.').filter(|s| !s.is_empty()).collect();
    if segments.len() < 2 {
        return Err("Google OAuth Client ID must contain dot-separated segments.".to_string());
    }
    let reversed: Vec<&str> = segments.into_iter().rev().collect();
    Ok(reversed.join("."))
}

pub fn reversed_client_id_redirect_uri(client_id: &str) -> Result<String, String> {
    Ok(format!("{}:/oauth2redirect", reversed_client_id_scheme(client_id)?))
}

pub fn parse_oauth_redirect_url(redirect_url: &str, expected_state: &str) -> Result<String, String> {
    let parsed = url::Url::parse(redirect_url.trim())
        .map_err(|e| format!("Invalid OAuth redirect URL: {e}"))?;
    let path = parsed.path();
    if path != "/oauth2redirect" && path != "/oauth2/callback" {
        return Err(format!("Unexpected OAuth redirect path '{path}'."));
    }

    let params: HashMap<String, String> = parsed
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    if params.get("state").map(String::as_str) != Some(expected_state) {
        return Err("OAuth state mismatch in callback.".to_string());
    }

    if let Some(err) = params.get("error").filter(|s| !s.is_empty()) {
        let desc = params
            .get("error_description")
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| err.clone());
        return Err(format!("Google OAuth error: {desc}"));
    }

    params
        .get("code")
        .filter(|s| !s.is_empty())
        .cloned()
        .ok_or_else(|| "OAuth callback did not include an authorization code.".to_string())
}

fn redact_query_param_fallback(raw: &str, key: &str) -> String {
    let needle = format!("{key}=");
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find(&needle) {
        let valid_boundary = pos == 0
            || matches!(rest.as_bytes()[pos - 1], b'?' | b'&');
        let prefix_end = pos + needle.len();
        out.push_str(&rest[..prefix_end]);
        let after = &rest[prefix_end..];
        if valid_boundary {
            out.push_str("<redacted>");
            if let Some(amp) = after.find('&') {
                rest = &after[amp..];
            } else {
                rest = "";
                break;
            }
        } else {
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

pub fn redact_oauth_url_for_log(url_str: &str) -> String {
    let trimmed = url_str.trim();
    if let Ok(mut parsed) = url::Url::parse(trimmed) {
        let pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(k, v)| {
                if k == "code" || k == "state" {
                    (k.into_owned(), "<redacted>".to_string())
                } else {
                    (k.into_owned(), v.into_owned())
                }
            })
            .collect();
        if !pairs.is_empty() {
            parsed.query_pairs_mut().clear().extend_pairs(pairs);
        }
        return parsed.to_string();
    }
    let step1 = redact_query_param_fallback(trimmed, "code");
    redact_query_param_fallback(&step1, "state")
}

pub fn handle_mobile_oauth_redirect(url_str: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url_str.trim()) else {
        return false;
    };
    let is_oauth_redirect = parsed.path() == "/oauth2redirect"
        || parsed.scheme().starts_with("com.googleusercontent.apps.");
    if !is_oauth_redirect {
        return false;
    }

    let redacted = redact_oauth_url_for_log(url_str);
    eprintln!("[SplitsOAuth] handle_mobile_oauth_redirect received: {redacted}");

    let callback_state = parsed
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned());

    let waiter = {
        let Ok(mut guard) = pending_mobile_oauth_cell().lock() else {
            return false;
        };
        let Some(existing) = guard.as_ref() else {
            eprintln!("[SplitsOAuth] handle_mobile_oauth_redirect: no pending waiter (already delivered or idle)");
            return false;
        };
        if callback_state.as_deref() != Some(existing.expected_state.as_str()) {
            eprintln!("[SplitsOAuth] handle_mobile_oauth_redirect: ignoring callback with mismatched state: {redacted}");
            return false;
        }
        guard.take()
    };

    let Some(waiter) = waiter else {
        return false;
    };

    let result = parse_oauth_redirect_url(url_str, &waiter.expected_state);
    match &result {
        Ok(_) => eprintln!("[SplitsOAuth] handle_mobile_oauth_redirect: parsed authorization code and signaled waiter"),
        Err(err) => eprintln!("[SplitsOAuth] handle_mobile_oauth_redirect: callback parse error: {err}"),
    }
    let _ = waiter.sender.send(result);
    true
}

pub fn register_pending_mobile_oauth_for_test(
    expected_state: &str,
) -> tokio::sync::oneshot::Receiver<Result<String, String>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    if let Ok(mut guard) = pending_mobile_oauth_cell().lock() {
        *guard = Some(PendingMobileOAuth {
            expected_state: expected_state.to_string(),
            sender: tx,
        });
    }
    rx
}

pub fn clear_pending_mobile_oauth_for_test() {
    if let Ok(mut guard) = pending_mobile_oauth_cell().lock() {
        *guard = None;
    }
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_aspi_splits_1coach_MainActivity_nativeHandleOAuthRedirect<'local>(
    mut env: jni::JNIEnv<'local>,
    _this: jni::objects::JObject<'local>,
    url: jni::objects::JString<'local>,
) -> jni::sys::jboolean {
    let Ok(url_str) = env.get_string(&url) else {
        eprintln!("[SplitsOAuth] JNI nativeHandleOAuthRedirect failed to read URL string");
        return jni::sys::JNI_FALSE;
    };
    let url_rust: String = url_str.into();
    let delivered = handle_mobile_oauth_redirect(&url_rust);
    if delivered {
        jni::sys::JNI_TRUE
    } else {
        jni::sys::JNI_FALSE
    }
}

pub async fn sign_in_mobile(app: &tauri::AppHandle, client_id: &str) -> Result<(), String> {
    sign_in_mobile_at(
        app,
        client_id,
        &CredentialStore::default_credentials_path(),
        &GoogleDriveSyncEndpoints::default(),
    )
    .await
}

pub async fn sign_in_mobile_at(
    app: &tauri::AppHandle,
    client_id: &str,
    creds_path: &Path,
    endpoints: &GoogleDriveSyncEndpoints,
) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;

    let stored = CredentialStore::read_google_drive_credentials_at(creds_path);
    let explicit_id = non_empty_trimmed(Some(client_id));
    let effective_id = explicit_id
        .clone()
        .or(stored.client_id)
        .unwrap_or_else(|| DEFAULT_ANDROID_GOOGLE_CLIENT_ID.to_string());
    let redirect_uri = reversed_client_id_redirect_uri(&effective_id)?;

    if explicit_id
        .as_deref()
        .is_some_and(|id| id != DEFAULT_ANDROID_GOOGLE_CLIENT_ID)
    {
        CredentialStore::save_google_drive_client_config_at(creds_path, &effective_id, Some(""))
            .map_err(|e| e.to_string())?;
    }

    let verifier = generate_code_verifier();
    let challenge = code_challenge_s256(&verifier);
    let expected_state = generate_code_verifier();

    let mut auth_url = url::Url::parse(&endpoints.auth_url)
        .map_err(|e| format!("Invalid Google OAuth auth URL: {e}"))?;
    auth_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &effective_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", DRIVE_APPDATA_SCOPE)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &expected_state);

    let (tx, rx) = tokio::sync::oneshot::channel::<Result<String, String>>();
    {
        let mut guard = pending_mobile_oauth_cell()
            .lock()
            .map_err(|_| "OAuth state lock poisoned.".to_string())?;
        *guard = Some(PendingMobileOAuth {
            expected_state: expected_state.clone(),
            sender: tx,
        });
    }
    let _cleanup = MobileOAuthCleanupGuard;

    eprintln!("[SplitsOAuth] sign_in_mobile waiting for OAuth redirect (redirect_uri={redirect_uri})");

    app.opener()
        .open_url(auth_url.as_str(), None::<&str>)
        .map_err(|e| format!("Failed to open browser for Google sign-in: {e}"))?;

    let code = tokio::time::timeout(std::time::Duration::from_secs(180), rx)
        .await
        .map_err(|_| "Google sign-in timed out after 180 seconds.".to_string())?
        .map_err(|_| "OAuth redirect listener was cancelled.".to_string())??;

    eprintln!("[SplitsOAuth] sign_in_mobile received authorization code; exchanging token...");

    let client = reqwest::Client::new();
    let form_params: Vec<(&str, &str)> = vec![
        ("code", code.as_str()),
        ("client_id", effective_id.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
        ("grant_type", "authorization_code"),
        ("code_verifier", verifier.as_str()),
    ];

    let token = post_token_request(&client, &endpoints.token_url, &form_params).await?;
    let expiry = Utc::now() + Duration::seconds(token.expires_in.unwrap_or(3600));
    CredentialStore::save_google_drive_tokens_at(
        creds_path,
        token.refresh_token.as_deref(),
        &token.access_token,
        &expiry.to_rfc3339(),
    )
    .map_err(|e| e.to_string())?;

    eprintln!("[SplitsOAuth] sign_in_mobile token exchange completed successfully");

    Ok(())
}

fn html_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn sanitize_upstream_error_body(status: reqwest::StatusCode, bytes: &[u8]) -> String {
    let raw = String::from_utf8_lossy(bytes);
    let trimmed = raw.trim();
    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) {
        if let Some(msg) = val
            .get("error")
            .and_then(|e| e.get("message").or(Some(e)))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let collapsed: String = msg.split_whitespace().collect::<Vec<_>>().join(" ");
            return collapsed.chars().take(256).collect();
        }
        if let Some(desc) = val
            .get("error_description")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let collapsed: String = desc.split_whitespace().collect::<Vec<_>>().join(" ");
            return collapsed.chars().take(256).collect();
        }
    }
    if trimmed.starts_with('<') {
        return format!("Upstream service unavailable (HTTP {})", status.as_u16());
    }
    if trimmed.is_empty() {
        return format!("HTTP {}", status.as_u16());
    }
    let collapsed: String = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(256).collect()
}

pub async fn wait_for_loopback_code(
    listener: &TcpListener,
    expected_state: &str,
    timeout: std::time::Duration,
) -> Result<String, String> {
    tokio::time::timeout(timeout, async {
        loop {
            let (mut socket, _) = listener
                .accept()
                .await
                .map_err(|e| format!("OAuth loopback accept error: {e}"))?;

            let mut buf = vec![0u8; 16_384];
            let n = socket
                .read(&mut buf)
                .await
                .map_err(|e| format!("OAuth loopback read error: {e}"))?;
            if n == 0 {
                continue;
            }
            let raw = String::from_utf8_lossy(&buf[..n]);
            let first_line = raw.lines().next().unwrap_or("");
            let mut parts = first_line.split_whitespace();
            let _method = parts.next();
            let target = parts.next().unwrap_or("/");

            let Ok(parsed) = url::Url::parse(&format!("http://127.0.0.1{target}")) else {
                write_http_response(
                    &mut socket,
                    "400 Bad Request",
                    "<p>Invalid OAuth callback URL.</p>",
                )
                .await;
                continue;
            };

            if parsed.path() != "/oauth2/callback" {
                write_http_response(&mut socket, "404 Not Found", "<p>Not Found</p>").await;
                continue;
            }

            let params: HashMap<String, String> = parsed
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();

            if params.get("state").map(String::as_str) != Some(expected_state) {
                write_http_response(
                    &mut socket,
                    "400 Bad Request",
                    "<!doctype html><html><body><h2>Security check failed</h2><p>OAuth state mismatch.</p></body></html>",
                )
                .await;
                continue;
            }

            if let Some(err) = params.get("error").filter(|s| !s.is_empty()) {
                let desc = params
                    .get("error_description")
                    .filter(|s| !s.is_empty())
                    .cloned()
                    .unwrap_or_else(|| err.clone());
                let safe_desc = html_escape(&desc);
                let html = format!(
                    "<!doctype html><html><body><h2>Google Drive connection cancelled</h2><p>{safe_desc}</p></body></html>"
                );
                write_http_response(&mut socket, "200 OK", &html).await;
                let truncated: String = desc.chars().take(256).collect();
                return Err(format!("Google OAuth error: {truncated}"));
            }

            let Some(code) = params.get("code").filter(|s| !s.is_empty()).cloned() else {
                write_http_response(
                    &mut socket,
                    "400 Bad Request",
                    "<!doctype html><html><body><h2>Authorization failed</h2><p>Missing authorization code.</p></body></html>",
                )
                .await;
                return Err("OAuth callback did not include an authorization code.".to_string());
            };

            let html = "<!doctype html><html><head><meta charset=\"utf-8\"><title>1Hz</title></head><body style=\"font-family:system-ui,-apple-system,sans-serif;padding:40px;text-align:center;\"><h2>Connected to 1Hz</h2><p>Google Drive appDataFolder access is enabled. You can close this tab.</p></body></html>";
            write_http_response(&mut socket, "200 OK", html).await;
            return Ok(code);
        }
    })
    .await
    .map_err(|_| "Google sign-in timed out after 180 seconds.".to_string())?
}

async fn write_http_response(socket: &mut tokio::net::TcpStream, status: &str, html: &str) {
    let body = html.as_bytes();
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nContent-Security-Policy: default-src 'none'\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = socket.write_all(header.as_bytes()).await;
    let _ = socket.write_all(body).await;
    let _ = socket.flush().await;
    let _ = socket.shutdown().await;
}

pub async fn valid_access_token_at(
    client: &reqwest::Client,
    creds_path: &Path,
    endpoints: &GoogleDriveSyncEndpoints,
    now: DateTime<Utc>,
) -> Result<String, String> {
    let creds = CredentialStore::read_google_drive_credentials_at(creds_path);
    if let (Some(access), Some(expiry_str)) = (&creds.access_token, &creds.token_expiry) {
        if let Some(expiry) = parse_iso8601_utc(expiry_str) {
            if expiry > now + Duration::seconds(60) {
                return Ok(access.clone());
            }
        }
    }

    let refresh_token = creds
        .refresh_token
        .ok_or_else(|| "Google Drive is not connected.".to_string())?;
    let client_id = creds
        .client_id
        .unwrap_or_else(|| default_google_client_id().to_string());
    let fallback_secret = if client_id == DEFAULT_DESKTOP_GOOGLE_CLIENT_ID {
        default_desktop_google_client_secret()
    } else {
        None
    };
    let effective_secret = creds.client_secret.or(fallback_secret);

    let mut form_params: Vec<(&str, &str)> = vec![
        ("refresh_token", refresh_token.as_str()),
        ("client_id", client_id.as_str()),
        ("grant_type", "refresh_token"),
    ];
    if let Some(ref secret) = effective_secret {
        form_params.push(("client_secret", secret.as_str()));
    }

    let token = post_token_request(client, &endpoints.token_url, &form_params).await?;
    let next_expiry = now + Duration::seconds(token.expires_in.unwrap_or(3600));
    CredentialStore::save_google_drive_tokens_at(
        creds_path,
        token.refresh_token.as_deref(),
        &token.access_token,
        &next_expiry.to_rfc3339(),
    )
    .map_err(|e| e.to_string())?;

    Ok(token.access_token)
}

async fn post_token_request(
    client: &reqwest::Client,
    token_url: &str,
    form_params: &[(&str, &str)],
) -> Result<TokenResponse, String> {
    let resp = client
        .post(token_url)
        .form(form_params)
        .send()
        .await
        .map_err(|e| format!("OAuth token request failed: {e}"))?;

    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Failed reading OAuth token response: {e}"))?;

    if !status.is_success() {
        if let Ok(err_obj) = serde_json::from_slice::<TokenErrorResponse>(&bytes) {
            let parts: Vec<String> = [err_obj.error, err_obj.error_description]
                .into_iter()
                .flatten()
                .collect();
            if !parts.is_empty() {
                return Err(format!("OAuth token exchange failed: {}", parts.join(": ")));
            }
        }
        return Err(format!(
            "OAuth token exchange failed ({status}): {}",
            sanitize_upstream_error_body(status, &bytes)
        ));
    }

    serde_json::from_slice::<TokenResponse>(&bytes)
        .map_err(|e| format!("Failed decoding OAuth token response: {e}"))
}

pub async fn sync_now(store: &SharedStore) -> CloudSyncReport {
    if SYNC_IN_FLIGHT
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return last_report_cell()
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_else(|| CloudSyncReport {
                pulled: vec![],
                pushed: vec![],
                equal: vec![],
                synced_at: Utc::now().to_rfc3339(),
                error: None,
            });
    }
    let _guard = InFlightGuard;

    let report = sync_now_at(
        store,
        &CredentialStore::default_credentials_path(),
        &GoogleDriveSyncEndpoints::default(),
    )
    .await;

    if let Ok(mut slot) = last_report_cell().lock() {
        *slot = Some(report.clone());
    }
    report
}

pub async fn sync_now_at(
    store: &SharedStore,
    creds_path: &Path,
    endpoints: &GoogleDriveSyncEndpoints,
) -> CloudSyncReport {
    let mut pulled = Vec::new();
    let mut pushed = Vec::new();
    let mut equal = Vec::new();

    match sync_now_inner(
        store,
        creds_path,
        endpoints,
        &mut pulled,
        &mut pushed,
        &mut equal,
    )
    .await
    {
        Ok(()) => CloudSyncReport {
            pulled,
            pushed,
            equal,
            synced_at: Utc::now().to_rfc3339(),
            error: None,
        },
        Err(err) => CloudSyncReport {
            pulled,
            pushed,
            equal,
            synced_at: Utc::now().to_rfc3339(),
            error: Some(err),
        },
    }
}

async fn sync_now_inner(
    store: &SharedStore,
    creds_path: &Path,
    endpoints: &GoogleDriveSyncEndpoints,
    pulled: &mut Vec<String>,
    pushed: &mut Vec<String>,
    equal: &mut Vec<String>,
) -> Result<(), String> {
    let client = reqwest::Client::new();
    let access_token = valid_access_token_at(&client, creds_path, endpoints, Utc::now()).await?;
    let remote_files = list_app_data_files(&client, endpoints, &access_token).await?;

    for &(filename, governance, mime_type) in GOVERNANCE_WHITELIST {
        let local_entry = store
            .read_bytes_with_mtime(filename)
            .map_err(|e| e.to_string())?;
        let remote_entry = remote_files.get(filename);

        match (local_entry, remote_entry) {
            (None, None) => {}
            (Some((local_bytes, _)), None) => {
                create_remote_file(
                    &client,
                    endpoints,
                    &access_token,
                    filename,
                    &local_bytes,
                    mime_type,
                )
                .await?;
                pushed.push(filename.to_string());
            }
            (None, Some(remote)) => {
                let remote_bytes =
                    download_remote_file(&client, endpoints, &access_token, &remote.id).await?;
                store
                    .write_cloud_synced_bytes(filename, &remote_bytes)
                    .map_err(|e| e.to_string())?;
                pulled.push(filename.to_string());
            }
            (Some((local_bytes, local_mtime)), Some(remote)) => {
                let local_md5 = md5_hex(&local_bytes);
                if remote
                    .md5_checksum
                    .as_deref()
                    .map(|m| m.eq_ignore_ascii_case(&local_md5))
                    == Some(true)
                {
                    equal.push(filename.to_string());
                    continue;
                }

                match governance {
                    SyncGovernance::RevisionJson => {
                        let remote_bytes =
                            download_remote_file(&client, endpoints, &access_token, &remote.id)
                                .await?;
                        if remote_bytes == local_bytes {
                            equal.push(filename.to_string());
                            continue;
                        }
                        let direction = resolve_revision_conflict(
                            &local_bytes,
                            local_mtime,
                            &remote_bytes,
                            remote.modified_at(),
                        );
                        apply_conflict_direction(
                            direction,
                            &client,
                            endpoints,
                            &access_token,
                            store,
                            filename,
                            mime_type,
                            &local_bytes,
                            &remote_bytes,
                            &remote.id,
                            pulled,
                            pushed,
                            equal,
                        )
                        .await?;
                    }
                    SyncGovernance::TimestampJson => {
                        let remote_bytes =
                            download_remote_file(&client, endpoints, &access_token, &remote.id)
                                .await?;
                        if remote_bytes == local_bytes {
                            equal.push(filename.to_string());
                            continue;
                        }
                        let direction = resolve_timestamp_conflict(
                            &local_bytes,
                            local_mtime,
                            &remote_bytes,
                            remote.modified_at(),
                        );
                        apply_conflict_direction(
                            direction,
                            &client,
                            endpoints,
                            &access_token,
                            store,
                            filename,
                            mime_type,
                            &local_bytes,
                            &remote_bytes,
                            &remote.id,
                            pulled,
                            pushed,
                            equal,
                        )
                        .await?;
                    }
                    SyncGovernance::MtimeFile => {
                        let remote_mtime =
                            remote.modified_at().unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
                        let delta_ms = (local_mtime - remote_mtime).num_milliseconds();
                        if delta_ms < -500 {
                            let remote_bytes =
                                download_remote_file(&client, endpoints, &access_token, &remote.id)
                                    .await?;
                            store
                                .write_cloud_synced_bytes(filename, &remote_bytes)
                                .map_err(|e| e.to_string())?;
                            pulled.push(filename.to_string());
                        } else if delta_ms > 500 {
                            update_remote_file(
                                &client,
                                endpoints,
                                &access_token,
                                &remote.id,
                                &local_bytes,
                                mime_type,
                            )
                            .await?;
                            pushed.push(filename.to_string());
                        } else {
                            equal.push(filename.to_string());
                        }
                    }
                }
            }
        }
    }

    if CredentialStore::read_sync_api_keys_at(creds_path) {
        sync_api_keys_inner(
            &client,
            endpoints,
            &access_token,
            creds_path,
            remote_files.get(API_KEYS_FILENAME),
            pulled,
            pushed,
            equal,
        )
        .await?;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn sync_api_keys_inner(
    client: &reqwest::Client,
    endpoints: &GoogleDriveSyncEndpoints,
    access_token: &str,
    creds_path: &Path,
    remote_entry: Option<&DriveFile>,
    pulled: &mut Vec<String>,
    pushed: &mut Vec<String>,
    equal: &mut Vec<String>,
) -> Result<(), String> {
    let (local_garmin, local_gemini, local_updated_at) =
        CredentialStore::read_api_keys_bundle_at(creds_path);
    let local_has_any = local_garmin.is_some() || local_gemini.is_some();

    match (local_has_any, remote_entry) {
        (false, None) => Ok(()),
        (true, None) => {
            let ts = match local_updated_at {
                Some(ts) => ts,
                None => {
                    let now_iso = Utc::now().to_rfc3339();
                    CredentialStore::set_api_keys_updated_at_at(creds_path, &now_iso)
                        .map_err(|e| e.to_string())?;
                    now_iso
                }
            };
            let payload = CloudApiKeysPayload {
                schema_version: 1,
                updated_at: ts,
                garmin_personal_api_key: local_garmin,
                gemini_api_key: local_gemini,
            };
            let bytes = serde_json::to_vec_pretty(&payload).map_err(|e| e.to_string())?;
            create_remote_file(
                client,
                endpoints,
                access_token,
                API_KEYS_FILENAME,
                &bytes,
                "application/json",
            )
            .await?;
            pushed.push(API_KEYS_FILENAME.to_string());
            Ok(())
        }
        (false, Some(remote)) => {
            let remote_bytes =
                download_remote_file(client, endpoints, access_token, &remote.id).await?;
            let payload: CloudApiKeysPayload = serde_json::from_slice(&remote_bytes)
                .map_err(|e| format!("Failed decoding remote {API_KEYS_FILENAME}: {e}"))?;
            let remote_garmin = non_empty_trimmed(payload.garmin_personal_api_key.as_deref());
            let remote_gemini = non_empty_trimmed(payload.gemini_api_key.as_deref());
            if remote_garmin.is_none() && remote_gemini.is_none() {
                equal.push(API_KEYS_FILENAME.to_string());
                return Ok(());
            }
            let ts = non_empty_trimmed(Some(&payload.updated_at))
                .or_else(|| remote.modified_time.clone())
                .unwrap_or_else(|| Utc::now().to_rfc3339());
            CredentialStore::hydrate_api_keys_at(
                creds_path,
                remote_garmin.as_deref(),
                remote_gemini.as_deref(),
                &ts,
            )
            .map_err(|e| e.to_string())?;
            pulled.push(API_KEYS_FILENAME.to_string());
            Ok(())
        }
        (true, Some(remote)) => {
            let remote_bytes =
                download_remote_file(client, endpoints, access_token, &remote.id).await?;
            let payload: CloudApiKeysPayload = serde_json::from_slice(&remote_bytes)
                .map_err(|e| format!("Failed decoding remote {API_KEYS_FILENAME}: {e}"))?;
            let remote_garmin = non_empty_trimmed(payload.garmin_personal_api_key.as_deref());
            let remote_gemini = non_empty_trimmed(payload.gemini_api_key.as_deref());

            if local_garmin == remote_garmin && local_gemini == remote_gemini {
                if local_updated_at.is_none() {
                    let ts = non_empty_trimmed(Some(&payload.updated_at))
                        .or_else(|| remote.modified_time.clone())
                        .unwrap_or_else(|| Utc::now().to_rfc3339());
                    CredentialStore::set_api_keys_updated_at_at(creds_path, &ts)
                        .map_err(|e| e.to_string())?;
                }
                equal.push(API_KEYS_FILENAME.to_string());
                return Ok(());
            }

            let local_ts = local_updated_at
                .as_deref()
                .and_then(parse_iso8601_utc)
                .unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
            let remote_ts = parse_iso8601_utc(&payload.updated_at)
                .or_else(|| remote.modified_at())
                .unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
            let delta_ms = (local_ts - remote_ts).num_milliseconds();
            let remote_is_newer = delta_ms < -500;
            let local_is_newer = delta_ms > 500;

            let merge_key = |local: &Option<String>, remote: &Option<String>| -> Option<String> {
                match (local, remote) {
                    (Some(l), Some(r)) => {
                        if remote_is_newer {
                            Some(r.clone())
                        } else {
                            Some(l.clone())
                        }
                    }
                    (Some(l), None) => Some(l.clone()),
                    (None, Some(r)) => Some(r.clone()),
                    (None, None) => None,
                }
            };

            let merged_garmin = merge_key(&local_garmin, &remote_garmin);
            let merged_gemini = merge_key(&local_gemini, &remote_gemini);
            let effective_dt = {
                let m = local_ts.max(remote_ts);
                if m == DateTime::<Utc>::UNIX_EPOCH {
                    Utc::now()
                } else {
                    m
                }
            };
            let effective_ts = effective_dt.to_rfc3339();

            let mut did_pull = false;
            let mut did_push = false;

            if merged_garmin != local_garmin || merged_gemini != local_gemini {
                CredentialStore::hydrate_api_keys_at(
                    creds_path,
                    merged_garmin.as_deref(),
                    merged_gemini.as_deref(),
                    &effective_ts,
                )
                .map_err(|e| e.to_string())?;
                pulled.push(API_KEYS_FILENAME.to_string());
                did_pull = true;
            }

            let remote_missing_merged_key = (merged_garmin.is_some() && remote_garmin.is_none())
                || (merged_gemini.is_some() && remote_gemini.is_none());
            if (merged_garmin != remote_garmin || merged_gemini != remote_gemini)
                && (local_is_newer || remote_missing_merged_key)
            {
                let next_payload = CloudApiKeysPayload {
                    schema_version: 1,
                    updated_at: effective_ts,
                    garmin_personal_api_key: merged_garmin,
                    gemini_api_key: merged_gemini,
                };
                let next_bytes =
                    serde_json::to_vec_pretty(&next_payload).map_err(|e| e.to_string())?;
                update_remote_file(
                    client,
                    endpoints,
                    access_token,
                    &remote.id,
                    &next_bytes,
                    "application/json",
                )
                .await?;
                pushed.push(API_KEYS_FILENAME.to_string());
                did_push = true;
            }

            if !did_pull && !did_push {
                equal.push(API_KEYS_FILENAME.to_string());
            }
            Ok(())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConflictDirection {
    PullRemote,
    PushLocal,
    Equal,
}

#[allow(clippy::too_many_arguments)]
async fn apply_conflict_direction(
    direction: ConflictDirection,
    client: &reqwest::Client,
    endpoints: &GoogleDriveSyncEndpoints,
    access_token: &str,
    store: &SharedStore,
    filename: &str,
    mime_type: &str,
    local_bytes: &[u8],
    remote_bytes: &[u8],
    remote_file_id: &str,
    pulled: &mut Vec<String>,
    pushed: &mut Vec<String>,
    equal: &mut Vec<String>,
) -> Result<(), String> {
    match direction {
        ConflictDirection::PullRemote => {
            store
                .write_cloud_synced_bytes(filename, remote_bytes)
                .map_err(|e| e.to_string())?;
            pulled.push(filename.to_string());
        }
        ConflictDirection::PushLocal => {
            update_remote_file(
                client,
                endpoints,
                access_token,
                remote_file_id,
                local_bytes,
                mime_type,
            )
            .await?;
            pushed.push(filename.to_string());
        }
        ConflictDirection::Equal => {
            equal.push(filename.to_string());
        }
    }
    Ok(())
}

fn resolve_revision_conflict(
    local_bytes: &[u8],
    local_mtime: DateTime<Utc>,
    remote_bytes: &[u8],
    remote_mtime: Option<DateTime<Utc>>,
) -> ConflictDirection {
    let local_rev = extract_revision(local_bytes);
    let remote_rev = extract_revision(remote_bytes);

    if let (Some(l), Some(r)) = (local_rev, remote_rev) {
        if l != r {
            return if r > l {
                ConflictDirection::PullRemote
            } else {
                ConflictDirection::PushLocal
            };
        }
    }

    resolve_timestamp_conflict(local_bytes, local_mtime, remote_bytes, remote_mtime)
}

fn resolve_timestamp_conflict(
    local_bytes: &[u8],
    local_mtime: DateTime<Utc>,
    remote_bytes: &[u8],
    remote_mtime: Option<DateTime<Utc>>,
) -> ConflictDirection {
    let local_ts = extract_timestamp(local_bytes).unwrap_or(local_mtime);
    let remote_ts = extract_timestamp(remote_bytes)
        .or(remote_mtime)
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
    let delta_ms = (local_ts - remote_ts).num_milliseconds();
    if delta_ms < -500 {
        ConflictDirection::PullRemote
    } else if delta_ms > 500 {
        ConflictDirection::PushLocal
    } else {
        ConflictDirection::Equal
    }
}

fn extract_revision(bytes: &[u8]) -> Option<i64> {
    let val: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    val.get("revision").and_then(|v| v.as_i64())
}

fn extract_timestamp(bytes: &[u8]) -> Option<DateTime<Utc>> {
    let val: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    for key in ["updated_at", "updatedAt", "generated_at"] {
        if let Some(s) = val.get(key).and_then(|v| v.as_str()) {
            if let Some(dt) = parse_iso8601_utc(s) {
                return Some(dt);
            }
        }
    }
    None
}

fn parse_iso8601_utc(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw.trim())
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

async fn list_app_data_files(
    client: &reqwest::Client,
    endpoints: &GoogleDriveSyncEndpoints,
    access_token: &str,
) -> Result<HashMap<String, DriveFile>, String> {
    let base = endpoints.drive_api_base.trim_end_matches('/');
    let url = format!(
        "{base}/files?spaces=appDataFolder&fields=files(id,name,modifiedTime,md5Checksum,size)&pageSize=100"
    );
    let resp = client
        .get(&url)
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| format!("Google Drive list failed: {e}"))?;
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Failed reading Google Drive list response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "Google Drive list error ({status}): {}",
            sanitize_upstream_error_body(status, &bytes)
        ));
    }

    let decoded: DriveFileListResponse = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Failed decoding Google Drive file list: {e}"))?;

    let mut by_name: HashMap<String, DriveFile> = HashMap::new();
    for file in decoded.files {
        match by_name.get(&file.name) {
            Some(existing) => {
                let existing_ts = existing.modified_at().unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
                let candidate_ts = file.modified_at().unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
                if candidate_ts > existing_ts {
                    by_name.insert(file.name.clone(), file);
                }
            }
            None => {
                by_name.insert(file.name.clone(), file);
            }
        }
    }
    Ok(by_name)
}

async fn download_remote_file(
    client: &reqwest::Client,
    endpoints: &GoogleDriveSyncEndpoints,
    access_token: &str,
    file_id: &str,
) -> Result<Vec<u8>, String> {
    let base = endpoints.drive_api_base.trim_end_matches('/');
    let url = format!("{base}/files/{file_id}?alt=media");
    let resp = client
        .get(&url)
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| format!("Google Drive download failed: {e}"))?;
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Failed reading Google Drive download body: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "Google Drive download error ({status}): {}",
            sanitize_upstream_error_body(status, &bytes)
        ));
    }
    Ok(bytes.to_vec())
}

async fn create_remote_file(
    client: &reqwest::Client,
    endpoints: &GoogleDriveSyncEndpoints,
    access_token: &str,
    filename: &str,
    data: &[u8],
    mime_type: &str,
) -> Result<(), String> {
    let base = endpoints.drive_upload_base.trim_end_matches('/');
    let url = format!(
        "{base}/files?uploadType=multipart&fields=id,name,modifiedTime,md5Checksum"
    );
    let boundary = format!("SplitsBoundary-{}", uuid::Uuid::new_v4());
    let metadata_json = serde_json::json!({
        "name": filename,
        "parents": ["appDataFolder"],
    })
    .to_string();

    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(b"Content-Type: application/json; charset=UTF-8\r\n\r\n");
    body.extend_from_slice(metadata_json.as_bytes());
    body.extend_from_slice(format!("\r\n--{boundary}\r\n").as_bytes());
    body.extend_from_slice(format!("Content-Type: {mime_type}\r\n\r\n").as_bytes());
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let resp = client
        .post(&url)
        .bearer_auth(access_token)
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/related; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .map_err(|e| format!("Google Drive create failed: {e}"))?;
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Failed reading Google Drive create response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "Google Drive create error ({status}): {}",
            sanitize_upstream_error_body(status, &bytes)
        ));
    }
    Ok(())
}

async fn update_remote_file(
    client: &reqwest::Client,
    endpoints: &GoogleDriveSyncEndpoints,
    access_token: &str,
    file_id: &str,
    data: &[u8],
    mime_type: &str,
) -> Result<(), String> {
    let base = endpoints.drive_upload_base.trim_end_matches('/');
    let url = format!(
        "{base}/files/{file_id}?uploadType=media&fields=id,name,modifiedTime,md5Checksum"
    );
    let resp = client
        .patch(&url)
        .bearer_auth(access_token)
        .header(reqwest::header::CONTENT_TYPE, mime_type)
        .body(data.to_vec())
        .send()
        .await
        .map_err(|e| format!("Google Drive update failed: {e}"))?;
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Failed reading Google Drive update response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "Google Drive update error ({status}): {}",
            sanitize_upstream_error_body(status, &bytes)
        ));
    }
    Ok(())
}
