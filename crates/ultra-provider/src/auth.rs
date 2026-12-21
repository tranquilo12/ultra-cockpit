//! Verified credentials and sessions.
//!
//! A [`VerifiedSession`] exists only after the provider confirmed which account its access token
//! belongs to. The manager refreshes once per profile at a time and never writes a credential.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::{Client, StatusCode};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::config::{EndpointConfig, join};
use crate::error::ProviderError;
use crate::http::{build_client, send};
#[cfg(target_os = "macos")]
pub use crate::keychain_macos::MacOsKeychainReader;
use crate::rfc3339;
pub use crate::secret::SecretToken;

const OAUTH_ERRORS: [&str; 7] = [
    "access_denied",
    "invalid_client",
    "invalid_grant",
    "invalid_request",
    "invalid_scope",
    "unauthorized_client",
    "unsupported_grant_type",
];

/// A token with less life than this is replaced.
pub const EARLY_REFRESH_S: i64 = 120;
/// A cached token with less life than this does not cover a failed refresh.
const MIN_FALLBACK_S: i64 = 15;
/// Longest token life that the manager believes.
const MAX_LIFETIME_S: i64 = 86_400;
const MAX_CREDENTIAL_BYTES: u64 = 65_536;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AuthError {
    #[error("no stored credential")]
    CredentialsMissing,
    #[error("the Keychain needs user interaction, which is disabled")]
    KeychainInteractionNotAllowed,
    #[error("the Keychain read failed with status {status}")]
    KeychainFailed { status: i32 },
    #[error("the stored credential is not valid: {0}")]
    MalformedCredentials(&'static str),
    #[error("only an authorized_user credential is supported")]
    UnsupportedCredentialType,
    #[error("the token endpoint refused the refresh: {code}")]
    RefreshRejected { code: String },
    #[error("the token refresh did not complete: {0}")]
    RefreshUnavailable(ProviderError),
    #[error("the account identity check did not complete: {0}")]
    IdentityUnavailable(ProviderError),
    #[error("the credential now belongs to a different account")]
    SubjectMismatch,
}

impl AuthError {
    /// A later attempt can succeed with the same credential.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::RefreshUnavailable(e) | Self::IdentityUnavailable(e) if e.is_retryable()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthSource {
    /// A generic password item that holds the CLI's OAuth JSON.
    OauthKeychain { service: String, account: String },
    /// An Application Default Credentials file of type `authorized_user`.
    AdcFile { path: PathBuf },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    OauthKeychain,
    AdcFile,
}

/// How one configured profile gets its credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileAuth {
    pub profile_id: String,
    pub source: AuthSource,
    /// Project for the public API. It overrides the project of an ADC file.
    pub quota_project: Option<String>,
    /// The subject that an earlier run recorded. A different account is refused.
    pub expected_subject_id: Option<String>,
}

/// An access token whose account is confirmed. Only [`SessionManager`] creates one.
#[derive(Debug)]
pub struct VerifiedSession {
    profile_id: String,
    verified_subject_id: String,
    verified_email_hash: Option<String>,
    access_token: SecretToken,
    expires_wall_s: i64,
    quota_project: Option<String>,
    auth_kind: AuthKind,
}

impl VerifiedSession {
    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }

    /// Lowercase hexadecimal SHA-256 of the OpenID `sub`.
    pub fn verified_subject_id(&self) -> &str {
        &self.verified_subject_id
    }

    /// Lowercase hexadecimal SHA-256 of the normalized verified OpenID `email`, if present.
    pub fn verified_email_hash(&self) -> Option<&str> {
        self.verified_email_hash.as_deref()
    }

    pub fn access_token(&self) -> &SecretToken {
        &self.access_token
    }

    pub fn expires_wall_s(&self) -> i64 {
        self.expires_wall_s
    }

    pub fn quota_project(&self) -> Option<&str> {
        self.quota_project.as_deref()
    }

    pub fn auth_kind(&self) -> AuthKind {
        self.auth_kind
    }
}

/// Reads one generic password. A call can block, so the manager runs it off the async workers.
pub trait KeychainReader: Send + Sync {
    fn read_generic_password(&self, service: &str, account: &str)
    -> Result<SecretToken, AuthError>;
}

/// An in-memory Keychain for tests and demonstrations.
#[derive(Default)]
pub struct MockKeychainReader {
    items: Mutex<HashMap<(String, String), SecretToken>>,
    failure: Mutex<Option<AuthError>>,
    reads: AtomicUsize,
}

impl MockKeychainReader {
    pub fn insert(&self, service: &str, account: &str, secret: impl Into<String>) {
        lock(&self.items).insert(
            (service.to_string(), account.to_string()),
            SecretToken::new(secret),
        );
    }

    /// Make every read fail, or clear the failure with `None`.
    pub fn fail_with(&self, failure: Option<AuthError>) {
        *lock(&self.failure) = failure;
    }

    pub fn read_count(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl KeychainReader for MockKeychainReader {
    fn read_generic_password(
        &self,
        service: &str,
        account: &str,
    ) -> Result<SecretToken, AuthError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if let Some(failure) = lock(&self.failure).clone() {
            return Err(failure);
        }
        lock(&self.items)
            .get(&(service.to_string(), account.to_string()))
            .cloned()
            .ok_or(AuthError::CredentialsMissing)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn now_wall_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Verified OpenID identity digests (never raw PII).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerifiedIdentity {
    pub verified_subject_id: String,
    pub verified_email_hash: Option<String>,
}

/// Normalize an email address and return its lowercase SHA-256 hex digest.
pub(crate) fn normalize_email_hash(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 320 || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let (local, domain) = trimmed.split_once('@')?;
    if local.is_empty() || domain.is_empty() || !domain.contains('.') || domain.contains('@') {
        return None;
    }
    let normalized = trimmed.to_ascii_lowercase();
    Some(hex::encode(Sha256::digest(normalized.as_bytes())))
}

/// `GET /v1/userinfo` and return the SHA-256 digests of `sub` and verified `email`.
/// No quota project goes to this surface.
pub(crate) async fn fetch_identity(
    client: &Client,
    config: &EndpointConfig,
    token: &SecretToken,
) -> Result<VerifiedIdentity, ProviderError> {
    #[derive(Deserialize)]
    struct UserInfo {
        sub: String,
        #[serde(default)]
        email: Option<String>,
        #[serde(default)]
        email_verified: Option<bool>,
    }

    let request = client
        .get(join(&config.identity, "/v1/userinfo"))
        .bearer_auth(token.expose());
    let body = send(request).await?.success_body()?;
    let info: UserInfo =
        serde_json::from_slice(&body).map_err(|_| ProviderError::Malformed("userinfo"))?;
    if info.sub.is_empty() || info.sub.len() > 255 {
        return Err(ProviderError::Malformed("userinfo subject"));
    }
    let verified_email_hash = if info.email_verified == Some(false) {
        None
    } else {
        info.email.as_deref().and_then(normalize_email_hash)
    };
    Ok(VerifiedIdentity {
        verified_subject_id: hex::encode(Sha256::digest(info.sub.as_bytes())),
        verified_email_hash,
    })
}

/// `GET /v1/userinfo` and return the SHA-256 of `sub`. No quota project goes to this surface.
pub(crate) async fn fetch_subject_id(
    client: &Client,
    config: &EndpointConfig,
    token: &SecretToken,
) -> Result<String, ProviderError> {
    Ok(fetch_identity(client, config, token)
        .await?
        .verified_subject_id)
}

/// The parts of a stored `authorized_user` credential that the manager uses.
///
/// The stored `token_uri` is not read: a secret goes only to the configured token endpoint.
struct Credential {
    client_id: String,
    client_secret: SecretToken,
    refresh_token: SecretToken,
    stored_access: Option<(SecretToken, i64)>,
    quota_project: Option<String>,
}

fn parse_credential(text: &str, require_type: bool) -> Result<Credential, AuthError> {
    let value: Value =
        serde_json::from_str(text).map_err(|_| AuthError::MalformedCredentials("not JSON"))?;
    if require_type && value.get("type").and_then(Value::as_str) != Some("authorized_user") {
        return Err(AuthError::UnsupportedCredentialType);
    }
    let text_field = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let required = |key: &'static str| {
        text_field(key)
            .map(str::to_string)
            .ok_or(AuthError::MalformedCredentials(key))
    };
    let stored_access = text_field("token")
        .zip(text_field("expiry").and_then(|t| rfc3339::parse(t, true)))
        .map(|(token, expires)| (SecretToken::new(token), expires));
    Ok(Credential {
        client_id: required("client_id")?,
        client_secret: SecretToken::new(required("client_secret")?),
        refresh_token: SecretToken::new(required("refresh_token")?),
        stored_access,
        quota_project: text_field("quota_project_id").map(str::to_string),
    })
}

fn read_adc_file(path: &Path) -> Result<String, AuthError> {
    let file = std::fs::File::open(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            AuthError::CredentialsMissing
        } else {
            AuthError::MalformedCredentials("the file cannot be opened")
        }
    })?;
    let mut text = String::new();
    file.take(MAX_CREDENTIAL_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|_| AuthError::MalformedCredentials("the file cannot be read"))?;
    if text.len() as u64 > MAX_CREDENTIAL_BYTES {
        return Err(AuthError::MalformedCredentials("the file is too large"));
    }
    Ok(text)
}

fn keychain_label(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

#[derive(Default)]
struct Slot {
    session: Option<Arc<VerifiedSession>>,
    origin: Option<(AuthSource, Option<String>)>,
    /// The first subject that this profile verified. It survives `invalidate`.
    pinned_subject: Option<String>,
    /// The provider rejected a token, so the stored access token is not trusted.
    force_refresh: bool,
    last_error: Option<AuthError>,
}

#[derive(Default)]
struct Entry {
    /// Count of completed attempts. A caller that waited shares the result of the attempt.
    completed: AtomicU64,
    slot: tokio::sync::Mutex<Slot>,
}

/// Cache of one verified session per profile.
pub struct SessionManager {
    config: EndpointConfig,
    http: Client,
    keychain: Arc<dyn KeychainReader>,
    entries: Mutex<HashMap<String, Arc<Entry>>>,
}

impl SessionManager {
    pub fn new(
        config: EndpointConfig,
        keychain: Arc<dyn KeychainReader>,
    ) -> Result<Self, ProviderError> {
        Ok(Self {
            http: build_client(&config)?,
            config,
            keychain,
            entries: Mutex::default(),
        })
    }

    /// Return the cached session, or read the credential, refresh it and verify the account.
    pub async fn session(&self, profile: &ProfileAuth) -> Result<Arc<VerifiedSession>, AuthError> {
        let entry = lock(&self.entries)
            .entry(profile.profile_id.clone())
            .or_default()
            .clone();
        let seen = entry.completed.load(Ordering::Acquire);
        let mut slot = entry.slot.lock().await;

        let origin = Some((profile.source.clone(), profile.quota_project.clone()));
        if slot.origin != origin {
            slot.session = None;
            slot.last_error = None;
            slot.force_refresh = false;
            slot.origin = origin;
        }
        let joined = entry.completed.load(Ordering::Acquire) != seen;
        if let Some(session) = &slot.session {
            if profile
                .expected_subject_id
                .as_ref()
                .is_some_and(|s| *s != session.verified_subject_id)
            {
                return Err(AuthError::SubjectMismatch);
            }
            if joined || session.expires_wall_s - now_wall_s() > EARLY_REFRESH_S {
                return Ok(session.clone());
            }
        }
        if joined && let Some(error) = &slot.last_error {
            return Err(error.clone());
        }

        let result = self.mint(profile, &slot).await;
        entry.completed.fetch_add(1, Ordering::Release);
        match result {
            Ok(session) => {
                let session = Arc::new(session);
                slot.pinned_subject = Some(session.verified_subject_id.clone());
                slot.force_refresh = false;
                slot.last_error = None;
                slot.session = Some(session.clone());
                Ok(session)
            }
            Err(error) => {
                // A verified token that still has time can cover an outage of the endpoints.
                if error.is_transient()
                    && let Some(session) = &slot.session
                    && session.expires_wall_s - now_wall_s() > MIN_FALLBACK_S
                {
                    tracing::warn!(profile_id = %profile.profile_id, %error, "refresh failed");
                    return Ok(session.clone());
                }
                slot.session = None;
                slot.last_error = Some(error.clone());
                Err(error)
            }
        }
    }

    /// Drop the cached token after a 401. The account binding stays.
    pub async fn invalidate(&self, profile_id: &str) {
        let entry = lock(&self.entries).get(profile_id).cloned();
        if let Some(entry) = entry {
            let mut slot = entry.slot.lock().await;
            slot.session = None;
            slot.last_error = None;
            slot.force_refresh = true;
        }
    }

    /// Remove all state, including the account binding. Use this only after an explicit sign-in.
    pub fn forget(&self, profile_id: &str) {
        lock(&self.entries).remove(profile_id);
    }

    async fn mint(&self, profile: &ProfileAuth, slot: &Slot) -> Result<VerifiedSession, AuthError> {
        let (credential, auth_kind) = self.load(&profile.source).await?;
        let quota_project = profile
            .quota_project
            .clone()
            .or_else(|| credential.quota_project.clone());
        let verified = |identity: VerifiedIdentity, access_token: SecretToken, expires_wall_s: i64| {
            let other = |known: &Option<String>| {
                known
                    .as_ref()
                    .is_some_and(|s| *s != identity.verified_subject_id)
            };
            if other(&profile.expected_subject_id) || other(&slot.pinned_subject) {
                return Err(AuthError::SubjectMismatch);
            }
            Ok(VerifiedSession {
                profile_id: profile.profile_id.clone(),
                verified_subject_id: identity.verified_subject_id,
                verified_email_hash: identity.verified_email_hash,
                access_token,
                expires_wall_s,
                quota_project: quota_project.clone(),
                auth_kind,
            })
        };

        if !slot.force_refresh
            && let Some((token, expires)) = &credential.stored_access
            && expires - now_wall_s() > EARLY_REFRESH_S
        {
            match fetch_identity(&self.http, &self.config, token).await {
                Ok(identity) => return verified(identity, token.clone(), *expires),
                // The stored token is dead. Refresh it below.
                Err(ProviderError::Unauthorized) => {}
                Err(error) => return Err(AuthError::IdentityUnavailable(error)),
            }
        }
        let (token, expires) = self.refresh(&credential).await?;
        let identity = fetch_identity(&self.http, &self.config, &token)
            .await
            .map_err(AuthError::IdentityUnavailable)?;
        verified(identity, token, expires)
    }

    async fn load(&self, source: &AuthSource) -> Result<(Credential, AuthKind), AuthError> {
        let worker_failed = |_| AuthError::MalformedCredentials("the credential read stopped");
        match source {
            AuthSource::OauthKeychain { service, account } => {
                if !keychain_label(service) || !keychain_label(account) {
                    return Err(AuthError::MalformedCredentials("Keychain item name"));
                }
                let (keychain, service, account) =
                    (self.keychain.clone(), service.clone(), account.clone());
                let secret = tokio::task::spawn_blocking(move || {
                    keychain.read_generic_password(&service, &account)
                })
                .await
                .map_err(worker_failed)??;
                Ok((
                    parse_credential(secret.expose(), false)?,
                    AuthKind::OauthKeychain,
                ))
            }
            AuthSource::AdcFile { path } => {
                let path = path.clone();
                let text = tokio::task::spawn_blocking(move || read_adc_file(&path))
                    .await
                    .map_err(worker_failed)??;
                Ok((parse_credential(&text, true)?, AuthKind::AdcFile))
            }
        }
    }

    async fn refresh(&self, credential: &Credential) -> Result<(SecretToken, i64), AuthError> {
        #[derive(Deserialize)]
        struct TokenReply {
            access_token: String,
            expires_in: i64,
        }

        let started = now_wall_s();
        let request = self.http.post(join(&self.config.oauth, "/token")).form(&[
            ("grant_type", "refresh_token"),
            ("client_id", credential.client_id.as_str()),
            ("client_secret", credential.client_secret.expose()),
            ("refresh_token", credential.refresh_token.expose()),
        ]);
        let reply = send(request).await.map_err(AuthError::RefreshUnavailable)?;
        if matches!(
            reply.status,
            StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) {
            let code = reply
                .body
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|v| {
                    let sent = v.get("error")?.as_str()?;
                    // Only a code of RFC 6749 leaves this function.
                    OAUTH_ERRORS.into_iter().find(|known| *known == sent)
                })
                .unwrap_or("unknown")
                .to_string();
            return Err(AuthError::RefreshRejected { code });
        }
        let body = reply
            .success_body()
            .map_err(AuthError::RefreshUnavailable)?;
        let token: TokenReply = serde_json::from_slice(&body)
            .ok()
            .filter(|t: &TokenReply| !t.access_token.is_empty() && t.expires_in > 0)
            .ok_or(AuthError::RefreshUnavailable(ProviderError::Malformed(
                "token reply",
            )))?;
        Ok((
            SecretToken::new(token.access_token),
            started + token.expires_in.min(MAX_LIFETIME_S),
        ))
    }
}
