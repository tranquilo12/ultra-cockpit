//! Per-identity, per-scope single-flight ADC token refresh coordinator (P0-5 / Sec. 2.6).
//!
//! Ensures Colab and Notebook OAuth scopes never cross-contaminate, shares in-flight refresh
//! results across concurrent waiters, bounds refresh duration, and never logs raw secrets.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

type OAuthBackoffKey = (String, Option<String>);
static OAUTH_REFRESH_BACKOFF: OnceLock<RwLock<HashMap<OAuthBackoffKey, Instant>>> = OnceLock::new();

fn normalize_opt(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

use serde::Deserialize;
use tokio::process::Command;
use tokio::sync::{Mutex, broadcast};

/// Redacted bearer token wrapper: `Debug` never prints raw credentials.
#[derive(Clone)]
pub struct SecretToken(Arc<str>);

impl SecretToken {
    pub fn new(raw: impl Into<String>) -> Self {
        Self(Arc::from(raw.into()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretToken([REDACTED])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ScopeKey {
    pub credential_id: String,
    pub adc_path: Option<String>,
    pub gcloud_config: Option<String>,
    pub quota_project: String,
    pub scope: String,
}

#[derive(Debug, Clone)]
pub struct CachedToken {
    pub opaque_token_id: String,
    pub expires_at: Instant,
}

#[derive(Clone, Debug)]
struct CachedGoogleAuth {
    token: SecretToken,
    quota_project: String,
    from_gcloud_cli: bool,
    expires_at: Instant,
}

#[derive(Deserialize)]
struct AdcFile {
    #[serde(rename = "type")]
    cred_type: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    refresh_token: Option<String>,
    quota_project_id: Option<String>,
}

#[derive(Deserialize)]
struct OAuthTokenResponse {
    access_token: String,
    #[serde(default = "default_expires_in")]
    expires_in: u64,
}

fn default_expires_in() -> u64 {
    3_600
}

pub struct SingleFlightAdc {
    cache: RwLock<HashMap<ScopeKey, CachedToken>>,
    in_flight: Mutex<HashMap<ScopeKey, broadcast::Sender<Result<CachedToken, String>>>>,
    google_cache: RwLock<HashMap<ScopeKey, CachedGoogleAuth>>,
    google_flights: Mutex<HashMap<ScopeKey, broadcast::Sender<Result<CachedGoogleAuth, String>>>>,
    timeout: Duration,
}

impl SingleFlightAdc {
    pub fn new(timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            cache: RwLock::new(HashMap::new()),
            in_flight: Mutex::new(HashMap::new()),
            google_cache: RwLock::new(HashMap::new()),
            google_flights: Mutex::new(HashMap::new()),
            timeout,
        })
    }

    pub async fn get_or_refresh<F, Fut>(
        &self,
        key: ScopeKey,
        refresh_fn: F,
    ) -> Result<CachedToken, String>
    where
        F: FnOnce(ScopeKey) -> Fut,
        Fut: std::future::Future<Output = Result<CachedToken, String>>,
    {
        // Fast path: lock-free / RwLock read check with >= 60s headroom.
        if let Ok(guard) = self.cache.read()
            && let Some(tok) = guard.get(&key)
            && tok.expires_at > Instant::now() + Duration::from_secs(60)
        {
            return Ok(tok.clone());
        }

        // Single-flight join or become leader.
        let maybe_rx = {
            let mut flights = self.in_flight.lock().await;
            if let Some(tx) = flights.get(&key) {
                Some(tx.subscribe())
            } else {
                let (tx, _rx) = broadcast::channel(4);
                flights.insert(key.clone(), tx);
                None
            }
        };

        if let Some(mut rx) = maybe_rx {
            return tokio::time::timeout(self.timeout, rx.recv())
                .await
                .map_err(|_| "ADC refresh waiter timed out".to_string())?
                .map_err(|e| format!("ADC broadcast error: {e}"))?;
        }

        let res = match tokio::time::timeout(self.timeout, refresh_fn(key.clone())).await {
            Ok(inner) => inner,
            Err(_) => Err("ADC token refresh exceeded bounded timeout".to_string()),
        };

        if let Ok(ref tok) = res
            && let Ok(mut guard) = self.cache.write()
        {
            guard.insert(key.clone(), tok.clone());
        }

        let tx = {
            let mut flights = self.in_flight.lock().await;
            flights.remove(&key)
        };
        if let Some(tx) = tx {
            let _ = tx.send(res.clone());
        }
        res
    }

    /// Obtain a live Google OAuth2 bearer token + quota project + whether it came from `gcloud` CLI
    /// for the default ADC identity (`"google-adc"`).
    pub async fn get_google_access_token(
        &self,
        http: &reqwest::Client,
        scope: &str,
        quota_project_fallback: &str,
    ) -> Result<(SecretToken, String, bool), String> {
        self.get_google_access_token_for(
            http,
            "google-adc",
            None,
            None,
            scope,
            quota_project_fallback,
        )
        .await
    }

    /// Obtain a live Google OAuth2 bearer token scoped strictly to `credential_id` (isolated per account).
    pub async fn get_google_access_token_for(
        &self,
        http: &reqwest::Client,
        credential_id: &str,
        adc_path: Option<&str>,
        gcloud_config: Option<&str>,
        scope: &str,
        quota_project_fallback: &str,
    ) -> Result<(SecretToken, String, bool), String> {
        let norm_adc = normalize_opt(adc_path);
        let norm_cfg = normalize_opt(gcloud_config);
        let key = ScopeKey {
            credential_id: credential_id.to_string(),
            adc_path: norm_adc,
            gcloud_config: norm_cfg,
            quota_project: quota_project_fallback.to_string(),
            scope: scope.to_string(),
        };

        if let Ok(guard) = self.google_cache.read()
            && let Some(hit) = guard.get(&key)
            && hit.expires_at > Instant::now() + Duration::from_secs(120)
        {
            return Ok((
                hit.token.clone(),
                hit.quota_project.clone(),
                hit.from_gcloud_cli,
            ));
        }

        let maybe_rx = {
            let mut flights = self.google_flights.lock().await;
            if let Some(tx) = flights.get(&key) {
                Some(tx.subscribe())
            } else {
                let (tx, _rx) = broadcast::channel(8);
                flights.insert(key.clone(), tx);
                None
            }
        };

        if let Some(mut rx) = maybe_rx {
            let hit = tokio::time::timeout(self.timeout, rx.recv())
                .await
                .map_err(|_| "ADC token waiter timed out".to_string())?
                .map_err(|e| format!("ADC broadcast error: {e}"))??;
            return Ok((hit.token, hit.quota_project, hit.from_gcloud_cli));
        }

        let res = tokio::time::timeout(
            self.timeout,
            refresh_google_adc_token(
                http,
                credential_id,
                adc_path,
                gcloud_config,
                quota_project_fallback,
            ),
        )
        .await
        .unwrap_or_else(|_| Err("ADC OAuth2 refresh timed out".to_string()));

        if let Ok(ref auth) = res
            && let Ok(mut guard) = self.google_cache.write()
        {
            guard.insert(key.clone(), auth.clone());
        }

        let tx = {
            let mut flights = self.google_flights.lock().await;
            flights.remove(&key)
        };
        if let Some(tx) = tx {
            let _ = tx.send(res.clone());
        }

        res.map(|auth| (auth.token, auth.quota_project, auth.from_gcloud_cli))
    }

    /// Invalidate cached Google access token (e.g., on HTTP 401 before single retry).
    pub fn invalidate_google_token(&self, scope: &str, quota_project_fallback: &str) {
        self.invalidate_google_token_for("google-adc", scope, quota_project_fallback);
    }

    pub fn invalidate_google_token_for(
        &self,
        credential_id: &str,
        scope: &str,
        quota_project_fallback: &str,
    ) {
        if let Ok(mut guard) = self.google_cache.write() {
            guard.retain(|k, _| {
                !(k.credential_id == credential_id
                    && k.scope == scope
                    && k.quota_project == quota_project_fallback)
            });
        }
    }

    pub fn invalidate_google_token_source(
        &self,
        credential_id: &str,
        adc_path: Option<&str>,
        gcloud_config: Option<&str>,
        scope: &str,
        quota_project_fallback: &str,
    ) {
        let key = ScopeKey {
            credential_id: credential_id.to_string(),
            adc_path: normalize_opt(adc_path),
            gcloud_config: normalize_opt(gcloud_config),
            quota_project: quota_project_fallback.to_string(),
            scope: scope.to_string(),
        };
        if let Ok(mut guard) = self.google_cache.write() {
            guard.remove(&key);
        }
    }
}

fn adc_file_path(explicit_adc: Option<&str>) -> Option<PathBuf> {
    if let Some(explicit) = explicit_adc
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
    {
        return explicit.is_file().then_some(explicit);
    }
    if let Some(explicit) = std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
    {
        return Some(explicit);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let std_adc = home.join(".config/gcloud/application_default_credentials.json");
    if std_adc.is_file() {
        Some(std_adc)
    } else {
        None
    }
}

async fn refresh_google_adc_token(
    http: &reqwest::Client,
    credential_id: &str,
    explicit_adc: Option<&str>,
    gcloud_config: Option<&str>,
    quota_project_fallback: &str,
) -> Result<CachedGoogleAuth, String> {
    let norm_adc = normalize_opt(explicit_adc);
    let norm_cfg = normalize_opt(gcloud_config);
    let explicit_adc_only = norm_adc.is_some() && norm_cfg.is_none();
    let backoff_key: OAuthBackoffKey = (credential_id.to_string(), norm_adc.clone());
    let backoff = OAUTH_REFRESH_BACKOFF.get_or_init(|| RwLock::new(HashMap::new()));
    let oauth_backed_off = backoff
        .read()
        .ok()
        .and_then(|g| g.get(&backoff_key).copied())
        .is_some_and(|until| Instant::now() < until);

    let use_adc_file = norm_adc.is_some() || norm_cfg.is_none();
    if use_adc_file {
        if oauth_backed_off {
            if explicit_adc_only {
                return Err("explicit ADC OAuth2 refresh is backed off".into());
            }
        } else if let Some(path) = adc_file_path(norm_adc.as_deref()) {
            let raw = match std::fs::read_to_string(&path) {
                Ok(r) => r,
                Err(e) if explicit_adc_only => {
                    return Err(format!("explicit ADC file unreadable: {e}"));
                }
                Err(_) => String::new(),
            };
            let parsed_adc = if raw.is_empty() {
                None
            } else {
                serde_json::from_str::<AdcFile>(&raw).ok()
            };
            match parsed_adc {
                Some(adc)
                    if adc.cred_type.as_deref() == Some("authorized_user")
                        && adc.client_id.is_some()
                        && adc.client_secret.is_some()
                        && adc.refresh_token.is_some() =>
                {
                    let cid = adc.client_id.unwrap_or_default();
                    let csec = adc.client_secret.unwrap_or_default();
                    let rtok = adc.refresh_token.unwrap_or_default();
                    let qp = adc
                        .quota_project_id
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| quota_project_fallback.to_string());

                    let resp = http
                        .post("https://oauth2.googleapis.com/token")
                        .form(&[
                            ("grant_type", "refresh_token"),
                            ("client_id", cid.as_str()),
                            ("client_secret", csec.as_str()),
                            ("refresh_token", rtok.as_str()),
                        ])
                        .send()
                        .await
                        .map_err(|e| format!("oauth2 token request failed: {e}"))?;

                    if resp.status().is_success() {
                        let parsed: OAuthTokenResponse = resp
                            .json()
                            .await
                            .map_err(|e| format!("oauth2 token JSON decode failed: {e}"))?;
                        let ttl_s = parsed.expires_in.clamp(180, 3_600);
                        return Ok(CachedGoogleAuth {
                            token: SecretToken::new(parsed.access_token),
                            quota_project: qp,
                            from_gcloud_cli: false,
                            expires_at: Instant::now() + Duration::from_secs(ttl_s),
                        });
                    }
                    let status = resp.status();
                    if matches!(
                        status,
                        reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::UNAUTHORIZED
                    ) && let Ok(mut guard) = backoff.write()
                    {
                        guard.insert(backoff_key, Instant::now() + Duration::from_secs(600));
                    }
                    if explicit_adc_only {
                        return Err(format!("explicit ADC OAuth2 refresh returned HTTP {status}"));
                    }
                }
                _ if explicit_adc_only => {
                    return Err(
                        "explicit ADC file is invalid or missing authorized_user fields".into(),
                    );
                }
                _ => {}
            }
        } else if explicit_adc_only {
            return Err("explicit ADC credentials file not found".into());
        }
    }

    // Fallback: single-flight `gcloud auth print-access-token` scoped by optional named configuration.
    let mut cmd = Command::new("gcloud");
    cmd.arg("--quiet");
    if let Some(cfg) = norm_cfg.as_deref() {
        cmd.args(["--configuration", cfg]);
    }
    cmd.args(["auth", "print-access-token"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = cmd
        .output()
        .await
        .map_err(|e| format!("gcloud print-access-token spawn error: {e}"))?;
    if !out.status.success() {
        return Err(format!("gcloud print-access-token exited {}", out.status));
    }
    let tok = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if tok.is_empty() {
        return Err("empty access token from gcloud".into());
    }
    Ok(CachedGoogleAuth {
        token: SecretToken::new(tok),
        quota_project: quota_project_fallback.to_string(),
        from_gcloud_cli: true,
        expires_at: Instant::now() + Duration::from_secs(3_000),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn secret_token_debug_is_redacted() {
        let tok = SecretToken::new("ya29.super-secret-value");
        let dbg = format!("{tok:?}");
        assert!(!dbg.contains("super-secret"));
        assert!(dbg.contains("REDACTED"));
    }

    #[tokio::test]
    async fn single_flight_coalesces_waiters_and_isolates_scopes() {
        let adc = SingleFlightAdc::new(Duration::from_secs(2));
        let calls = Arc::new(AtomicUsize::new(0));

        let k_colab = ScopeKey {
            credential_id: "acct-1".into(),
            adc_path: None,
            gcloud_config: None,
            quota_project: "my-ai-searcher-1681174227601".into(),
            scope: "colab".into(),
        };
        let k_notebook = ScopeKey {
            credential_id: "acct-1".into(),
            adc_path: None,
            gcloud_config: None,
            quota_project: "my-ai-searcher-1681174227601".into(),
            scope: "notebook".into(),
        };

        let a1 = adc.clone();
        let c1 = calls.clone();
        let kc1 = k_colab.clone();
        let h1 = tokio::spawn(async move {
            a1.get_or_refresh(kc1, |_| async move {
                c1.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(40)).await;
                Ok(CachedToken {
                    opaque_token_id: "tok-colab".into(),
                    expires_at: Instant::now() + Duration::from_secs(300),
                })
            })
            .await
        });

        let a2 = adc.clone();
        let c2 = calls.clone();
        let kc2 = k_colab.clone();
        let h2 = tokio::spawn(async move {
            a2.get_or_refresh(kc2, |_| async move {
                c2.fetch_add(1, Ordering::SeqCst);
                Ok(CachedToken {
                    opaque_token_id: "tok-should-not-run".into(),
                    expires_at: Instant::now() + Duration::from_secs(300),
                })
            })
            .await
        });

        let (r1, r2) = tokio::join!(h1, h2);
        assert_eq!(r1.unwrap().unwrap().opaque_token_id, "tok-colab");
        assert_eq!(r2.unwrap().unwrap().opaque_token_id, "tok-colab");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let rn = adc
            .get_or_refresh(k_notebook, |_| async {
                Ok(CachedToken {
                    opaque_token_id: "tok-notebook".into(),
                    expires_at: Instant::now() + Duration::from_secs(300),
                })
            })
            .await
            .unwrap();
        assert_eq!(rn.opaque_token_id, "tok-notebook");
    }

    #[tokio::test]
    async fn scope_key_isolates_credential_sources_and_explicit_adc_refuses_ambient_fallback() {
        let adc = SingleFlightAdc::new(Duration::from_secs(2));
        let k_a = ScopeKey {
            credential_id: "acct-1".into(),
            adc_path: Some("/tmp/adc-a.json".into()),
            gcloud_config: None,
            quota_project: "proj".into(),
            scope: "scope".into(),
        };
        let k_b = ScopeKey {
            credential_id: "acct-1".into(),
            adc_path: Some("/tmp/adc-b.json".into()),
            gcloud_config: None,
            quota_project: "proj".into(),
            scope: "scope".into(),
        };
        let k_cfg = ScopeKey {
            credential_id: "acct-1".into(),
            adc_path: None,
            gcloud_config: Some("cfg-1".into()),
            quota_project: "proj".into(),
            scope: "scope".into(),
        };
        assert_ne!(k_a, k_b);
        assert_ne!(k_a, k_cfg);
        assert_ne!(k_b, k_cfg);

        // Missing explicit ADC with no gcloud_config MUST fail instead of calling ambient gcloud.
        let http = reqwest::Client::new();
        let err = adc
            .get_google_access_token_for(
                &http,
                "acct-explicit-missing",
                Some("/nonexistent/ultra-cockpit-missing-adc.json"),
                None,
                "https://www.googleapis.com/auth/cloud-platform",
                "proj",
            )
            .await
            .unwrap_err();
        assert!(err.contains("explicit ADC"), "{err}");
    }
}
