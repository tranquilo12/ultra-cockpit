//! Zero-spawn HTTP/2 Google Cloud REST collectors (`BigQuery`, `ServiceUsage`, `CloudBilling`,
//! `BillingBudgets`) and concurrent HTTP/1.1 keep-alive local service probes.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ultra_contract::{GcpBillingView, GcpServiceSpendView, LiveServiceProbeView};
use ultra_domain::MicroUsd;

use crate::adc::SingleFlightAdc;

const GOOGLE_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const METADATA_TTL: Duration = Duration::from_secs(1_800);
const BQ_FRESH_TTL: Duration = Duration::from_secs(60);
const SUBJECT_CACHE_TTL: Duration = Duration::from_secs(300);
const USERINFO_URL: &str = "https://openidconnect.googleapis.com/v1/userinfo";

#[derive(Debug, Clone)]
pub struct GcpServiceMeta {
    pub colaboratory_enabled: bool,
    pub notebook_enabled: bool,
    pub billing_budgets_enabled: bool,
    pub budget_note: Option<String>,
    pub fetched_wall_s: i64,
}

type BqCacheEntry = (Instant, String, GcpBillingView);

#[derive(Clone)]
pub struct GcpHttpClient {
    http: reqwest::Client,
    local_http: reqwest::Client,
    adc: Arc<SingleFlightAdc>,
    table_cache: Arc<RwLock<HashMap<String, (Instant, String)>>>,
    meta_cache: Arc<RwLock<HashMap<String, (Instant, GcpServiceMeta)>>>,
    bq_cache: Arc<RwLock<HashMap<String, BqCacheEntry>>>,
    subject_cache: Arc<RwLock<HashMap<(String, String), Instant>>>,
}

static SHARED_GCP_HTTP: OnceLock<GcpHttpClient> = OnceLock::new();

impl GcpHttpClient {
    pub fn shared() -> &'static Self {
        SHARED_GCP_HTTP.get_or_init(Self::new)
    }

    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .use_rustls_tls()
            .http2_adaptive_window(true)
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(8)
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(12))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let local_http = reqwest::Client::builder()
            .no_proxy()
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(60))
            .pool_max_idle_per_host(4)
            .connect_timeout(Duration::from_millis(250))
            .timeout(Duration::from_millis(500))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            http,
            local_http,
            adc: SingleFlightAdc::new(Duration::from_secs(12)),
            table_cache: Arc::new(RwLock::new(HashMap::new())),
            meta_cache: Arc::new(RwLock::new(HashMap::new())),
            bq_cache: Arc::new(RwLock::new(HashMap::new())),
            subject_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn http_client(&self) -> &reqwest::Client {
        &self.http
    }

    pub fn local_client(&self) -> &reqwest::Client {
        &self.local_http
    }

    /// Pre-warm OAuth2 access token so subsequent API calls don't block on token exchange.
    pub async fn warm_token(&self, project: &str) -> Result<(), String> {
        self.warm_token_for("google-adc", None, None, project).await
    }

    pub async fn warm_token_for(
        &self,
        credential_id: &str,
        adc_path: Option<&str>,
        gcloud_config: Option<&str>,
        project: &str,
    ) -> Result<(), String> {
        let _ = self
            .adc
            .get_google_access_token_for(
                &self.http,
                credential_id,
                adc_path,
                gcloud_config,
                GOOGLE_SCOPE,
                project,
            )
            .await?;
        Ok(())
    }

    pub async fn google_access_token(
        &self,
        project: &str,
    ) -> Result<(crate::adc::SecretToken, String), String> {
        self.google_access_token_for("google-adc", None, None, project)
            .await
    }

    pub async fn google_access_token_for(
        &self,
        credential_id: &str,
        adc_path: Option<&str>,
        gcloud_config: Option<&str>,
        project: &str,
    ) -> Result<(crate::adc::SecretToken, String), String> {
        let (tok, qp, _from_cli) = self
            .adc
            .get_google_access_token_for(
                &self.http,
                credential_id,
                adc_path,
                gcloud_config,
                GOOGLE_SCOPE,
                project,
            )
            .await?;
        Ok((tok, qp))
    }

    /// Confirm that `token` belongs to `expected_subject_id` (lowercase hex SHA-256 of OpenID `sub`).
    /// Cached per `(token_sha256, expected_subject_id)` for 5 minutes.
    pub async fn verify_google_subject(
        &self,
        token: &crate::adc::SecretToken,
        expected_subject_id: &str,
    ) -> Result<(), String> {
        let tok_hash = hex::encode(Sha256::digest(token.expose().as_bytes()));
        let key = (tok_hash, expected_subject_id.to_string());
        if let Ok(guard) = self.subject_cache.read()
            && guard.get(&key).is_some_and(|exp| Instant::now() < *exp)
        {
            return Ok(());
        }
        let resp = self
            .http
            .get(USERINFO_URL)
            .bearer_auth(token.expose())
            .send()
            .await
            .map_err(|e| format!("userinfo identity check failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("userinfo identity check returned HTTP {}", resp.status()));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| format!("userinfo JSON decode failed: {e}"))?;
        let Some(sub) = body.get("sub").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            return Err("userinfo response missing subject".into());
        };
        let actual_hash = hex::encode(Sha256::digest(sub.as_bytes()));
        if actual_hash != expected_subject_id {
            return Err("GCP credential subject does not match approved account".into());
        }
        if let Ok(mut guard) = self.subject_cache.write() {
            guard.insert(key, Instant::now() + SUBJECT_CACHE_TTL);
        }
        Ok(())
    }

    async fn bearer_headers_for(
        &self,
        credential_id: &str,
        adc_path: Option<&str>,
        gcloud_config: Option<&str>,
        project: &str,
    ) -> Result<(String, String, bool), String> {
        let (tok, qp, from_cli) = self
            .adc
            .get_google_access_token_for(
                &self.http,
                credential_id,
                adc_path,
                gcloud_config,
                GOOGLE_SCOPE,
                project,
            )
            .await?;
        Ok((format!("Bearer {}", tok.expose()), qp, from_cli))
    }

    /// Discover BigQuery billing export table directly via BigQuery REST API (30 min cached).
    pub async fn discover_bq_table(&self, project: &str, default_table: &str) -> String {
        self.discover_bq_table_for("google-adc", None, None, project, default_table)
            .await
    }

    pub async fn discover_bq_table_for(
        &self,
        credential_id: &str,
        adc_path: Option<&str>,
        gcloud_config: Option<&str>,
        project: &str,
        default_table: &str,
    ) -> String {
        let cache_key = format!("{credential_id}:{project}");
        if let Ok(guard) = self.table_cache.read()
            && let Some((ts, cached_tbl)) = guard.get(&cache_key)
            && ts.elapsed() < METADATA_TTL
        {
            return cached_tbl.clone();
        }

        let Ok((auth, qp, _)) = self
            .bearer_headers_for(credential_id, adc_path, gcloud_config, project)
            .await
        else {
            return default_table.to_string();
        };
        let url = format!(
            "https://bigquery.googleapis.com/bigquery/v2/projects/{project}/datasets/billing_export/tables"
        );
        let resp = self
            .http
            .get(&url)
            .header("authorization", auth)
            .header("x-goog-user-project", &qp)
            .send()
            .await;

        if let Ok(r) = resp
            && r.status().is_success()
            && let Ok(v) = r.json::<Value>().await
            && let Some(tables) = v.get("tables").and_then(|t| t.as_array())
        {
            for item in tables {
                if let Some(tid) = item
                    .pointer("/tableReference/tableId")
                    .and_then(|x| x.as_str())
                    && tid.starts_with("gcp_billing_export_v1_")
                {
                    let fqn = format!("{project}.billing_export.{tid}");
                    if let Ok(mut guard) = self.table_cache.write() {
                        guard.insert(cache_key, (Instant::now(), fqn.clone()));
                    }
                    return fqn;
                }
            }
        }
        default_table.to_string()
    }

    /// Query BigQuery billing export with a 60 s coherence cache over HTTP/2 (`jobs.query`).
    pub async fn collect_gcp_billing(
        &self,
        project: &str,
        table: &str,
    ) -> Result<GcpBillingView, String> {
        self.collect_gcp_billing_for("google-adc", None, None, project, table)
            .await
    }

    pub async fn collect_gcp_billing_for(
        &self,
        credential_id: &str,
        adc_path: Option<&str>,
        gcloud_config: Option<&str>,
        project: &str,
        table: &str,
    ) -> Result<GcpBillingView, String> {
        let now = now_wall_s();
        let (_, _, hourly_cutoff) = utc_bq_cache_bounds(now);
        let cache_key = format!("{credential_id}:{project}:{table}");
        if let Ok(guard) = self.bq_cache.read()
            && let Some((ts, cached_bucket, view)) = guard.get(&cache_key)
            && ts.elapsed() < BQ_FRESH_TTL
            && *cached_bucket == hourly_cutoff
        {
            let mut fresh = view.clone();
            fresh.observed_wall_s = Some(now);
            return Ok(fresh);
        }

        let view = self
            .collect_gcp_billing_live_for(credential_id, adc_path, gcloud_config, project, table)
            .await?;
        if let Ok(mut guard) = self.bq_cache.write() {
            guard.insert(cache_key, (Instant::now(), hourly_cutoff, view.clone()));
        }
        Ok(view)
    }

    /// Always query BigQuery billing export live over HTTP/2 (`JOB_CREATION_OPTIONAL`, query cache enabled).
    pub async fn collect_gcp_billing_live(
        &self,
        project: &str,
        table: &str,
    ) -> Result<GcpBillingView, String> {
        self.collect_gcp_billing_live_for("google-adc", None, None, project, table)
            .await
    }

    pub async fn collect_gcp_billing_live_for(
        &self,
        credential_id: &str,
        adc_path: Option<&str>,
        gcloud_config: Option<&str>,
        project: &str,
        table: &str,
    ) -> Result<GcpBillingView, String> {
        let now = now_wall_s();
        // Use deterministic UTC bounds (quantized to 5-minute bucket) so BigQuery `useQueryCache` hits!
        let (inv_month, part_cutoff, hourly_cutoff) = utc_bq_cache_bounds(now);
        let sql = format!(
            "WITH base AS (
               SELECT
                 invoice.month AS invoice_month,
                 service.description AS service_name,
                 project.id AS project_id,
                 cost,
                 IFNULL((SELECT SUM(c.amount) FROM UNNEST(credits) c), 0) AS credit_amount,
                 export_time,
                 usage_start_time
               FROM `{table}`
               WHERE _PARTITIONTIME >= TIMESTAMP('{part_cutoff}')
                 AND invoice.month = '{inv_month}'
             ),
             svc AS (
               SELECT
                 MAX(invoice_month) AS invoice_month,
                 service_name,
                 project_id,
                 ROUND(IFNULL(SUM(cost), 0), 6) AS svc_gross_usd,
                 ROUND(IFNULL(SUM(credit_amount), 0), 6) AS svc_credits_usd,
                 ROUND(IFNULL(SUM(IF(usage_start_time >= TIMESTAMP('{hourly_cutoff}'), cost, 0)), 0), 6) AS svc_hourly_usd,
                 MAX(CAST(export_time AS STRING)) AS max_export_time
               FROM base
               GROUP BY service_name, project_id
             )
             SELECT
               COALESCE(MAX(invoice_month) OVER(), '{inv_month}') AS invoice_month,
               ROUND(IFNULL(SUM(svc_gross_usd) OVER(), 0), 6) AS total_gross_usd,
               ROUND(IFNULL(SUM(svc_credits_usd) OVER(), 0), 6) AS total_credits_usd,
               ROUND(IFNULL(SUM(svc_hourly_usd) OVER(), 0), 6) AS hourly_gross_usd,
               MAX(max_export_time) OVER() AS latest_export_time,
               service_name,
               project_id,
               svc_gross_usd,
               svc_credits_usd
             FROM svc
             ORDER BY svc_gross_usd DESC
             LIMIT 15"
        );

        let url =
            format!("https://bigquery.googleapis.com/bigquery/v2/projects/{project}/queries");
        let payload = json!({
            "query": sql,
            "useLegacySql": false,
            "useQueryCache": true,
            "jobCreationMode": "JOB_CREATION_OPTIONAL",
            "timeoutMs": 10_000,
            "maxResults": 15
        });

        let (auth, qp, _) = self
            .bearer_headers_for(credential_id, adc_path, gcloud_config, project)
            .await?;
        let resp = self
            .http
            .post(&url)
            .header("authorization", &auth)
            .header("x-goog-user-project", &qp)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("BigQuery REST request failed: {e}"))?;

        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            self.adc.invalidate_google_token_source(
                credential_id,
                adc_path,
                gcloud_config,
                GOOGLE_SCOPE,
                project,
            );
        }
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(format!("BigQuery REST HTTP {status}: {text}"));
        }

        let mut body: Value = resp
            .json()
            .await
            .map_err(|e| format!("BigQuery REST JSON decode error: {e}"))?;

        if body.get("jobComplete").and_then(|b| b.as_bool()) == Some(false)
            && let Some(job_id) = body
                .pointer("/jobReference/jobId")
                .and_then(|x| x.as_str())
        {
            let poll_url = format!(
                "https://bigquery.googleapis.com/bigquery/v2/projects/{project}/queries/{job_id}?timeoutMs=10000&maxResults=15"
            );
            if let Ok(r2) = self
                .http
                .get(&poll_url)
                .header("authorization", &auth)
                .header("x-goog-user-project", &qp)
                .send()
                .await
                && r2.status().is_success()
                && let Ok(v2) = r2.json::<Value>().await
            {
                body = v2;
            }
        }

        parse_bq_rest_response(&body, &inv_month, "BigQuery REST HTTP/2", now)
    }

    /// Fetch GCP ServiceUsage (`colaboratory`, `notebook`, `billingbudgets`) and budget metadata
    /// concurrently via HTTP/2 REST APIs with a 30-minute in-memory TTL.
    pub async fn collect_service_metadata(&self, project: &str) -> Result<GcpServiceMeta, String> {
        self.collect_service_metadata_for("google-adc", None, None, project)
            .await
    }

    pub async fn collect_service_metadata_for(
        &self,
        credential_id: &str,
        adc_path: Option<&str>,
        gcloud_config: Option<&str>,
        project: &str,
    ) -> Result<GcpServiceMeta, String> {
        let cache_key = format!("{credential_id}:{project}");
        if let Ok(guard) = self.meta_cache.read()
            && let Some((ts, meta)) = guard.get(&cache_key)
            && ts.elapsed() < METADATA_TTL
        {
            return Ok(meta.clone());
        }

        let (auth, qp, from_cli) = self
            .bearer_headers_for(credential_id, adc_path, gcloud_config, project)
            .await?;
        let su_url = format!(
            "https://serviceusage.googleapis.com/v1/projects/{project}/services:batchGet\
             ?names=projects/{project}/services/colaboratory.googleapis.com\
             &names=projects/{project}/services/notebook.googleapis.com\
             &names=projects/{project}/services/billingbudgets.googleapis.com"
        );
        let billing_info_url =
            format!("https://cloudbilling.googleapis.com/v1/projects/{project}/billingInfo");

        let mut su_req = self.http.get(&su_url).header("authorization", &auth);
        if !from_cli {
            su_req = su_req.header("x-goog-user-project", &qp);
        }
        let bi_req = self
            .http
            .get(&billing_info_url)
            .header("authorization", &auth)
            .header("x-goog-user-project", &qp);

        let (su_res, bi_res) = tokio::join!(su_req.send(), bi_req.send());

        let su_resp = su_res.map_err(|e| format!("ServiceUsage REST failed: {e}"))?;
        if !su_resp.status().is_success() {
            let st = su_resp.status();
            let txt = su_resp.text().await.unwrap_or_default();
            return Err(format!("ServiceUsage HTTP {st}: {txt}"));
        }
        let su_json: Value = su_resp
            .json()
            .await
            .map_err(|e| format!("ServiceUsage JSON failed: {e}"))?;
        let (colab_en, notebook_en, budgets_en) = parse_service_usage_batch(&su_json);

        let mut budget_note = None;
        if budgets_en
            && let Ok(bi_resp) = bi_res
            && bi_resp.status().is_success()
            && let Ok(bi_json) = bi_resp.json::<Value>().await
            && let Some(acct_name) = bi_json
                .get("billingAccountName")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let b_url = format!("https://billingbudgets.googleapis.com/v1/{acct_name}/budgets");
            let mut b_req = self.http.get(&b_url).header("authorization", &auth);
            if !from_cli {
                b_req = b_req.header("x-goog-user-project", &qp);
            }
            if let Ok(b_resp) = b_req.send().await
                && b_resp.status().is_success()
                && let Ok(b_json) = b_resp.json::<Value>().await
            {
                budget_note = parse_budgets_note(&b_json);
            }
        }

        let meta = GcpServiceMeta {
            colaboratory_enabled: colab_en,
            notebook_enabled: notebook_en,
            billing_budgets_enabled: budgets_en,
            budget_note,
            fetched_wall_s: now_wall_s(),
        };
        if let Ok(mut guard) = self.meta_cache.write() {
            guard.insert(cache_key, (Instant::now(), meta.clone()));
        }
        Ok(meta)
    }

    /// Concurrent HTTP keep-alive local service probe over `127.0.0.1` (zero `Connection: close` churn).
    pub async fn probe_local_services_async(&self) -> Vec<LiveServiceProbeView> {
        let now = now_wall_s();
        let (r1, r2, r3, r4) = tokio::join!(
            self.probe_one_json(
                "mlx-dspark",
                "MLX Local (T0)",
                "http://127.0.0.1:18128/v1/models",
                now
            ),
            self.probe_one_json(
                "litellm-proxy",
                "LiteLLM Proxy",
                "http://127.0.0.1:4001/health/readiness",
                now
            ),
            self.probe_one_json(
                "prometheus",
                "Prometheus",
                "http://127.0.0.1:9090/-/ready",
                now
            ),
            self.probe_one_json(
                "cockpit-mcp",
                "Cockpit MCP",
                "http://127.0.0.1:4011/health",
                now
            ),
        );
        vec![r1, r2, r3, r4]
    }

    /// Concurrent keep-alive loopback URL probe helper for deterministic benchmarking (M7).
    pub async fn probe_four_urls_concurrent(&self, urls: [&str; 4]) -> Vec<Result<u16, String>> {
        let send_one = |u: &str| {
            let c = self.local_http.clone();
            let url = u.to_string();
            async move {
                let r = c
                    .get(&url)
                    .send()
                    .await
                    .map_err(|e| format!("{url}: {e}"))?;
                let code = r.status().as_u16();
                let _ = r.bytes().await;
                Ok(code)
            }
        };
        let (a, b, c, d) = tokio::join!(
            send_one(urls[0]),
            send_one(urls[1]),
            send_one(urls[2]),
            send_one(urls[3])
        );
        vec![a, b, c, d]
    }

    async fn probe_one_json(
        &self,
        service_id: &str,
        label: &str,
        url: &str,
        checked_wall_s: i64,
    ) -> LiveServiceProbeView {
        let endpoint = url.strip_prefix("http://").unwrap_or(url).to_string();
        let t0 = Instant::now();
        match self.local_http.get(url).send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                let ms = t0.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
                if code != 200 {
                    return LiveServiceProbeView {
                        service_id: service_id.into(),
                        label: label.into(),
                        endpoint,
                        ok: false,
                        status_text: format!("HTTP {code}"),
                        detail: format!("Unexpected HTTP {code}"),
                        latency_ms: Some(ms),
                        checked_wall_s,
                    };
                }
                let (status_text, detail) = match service_id {
                    "mlx-dspark" => {
                        if let Ok(v) = serde_json::from_str::<Value>(&body)
                            && let Some(first) = v
                                .get("data")
                                .and_then(|d| d.as_array())
                                .and_then(|a| a.first())
                        {
                            let id = first
                                .get("id")
                                .and_then(|x| x.as_str())
                                .unwrap_or("loaded");
                            let pool = first.get("x_mlx_pool");
                            let mode = pool
                                .and_then(|p| p.get("mode"))
                                .and_then(|x| x.as_str())
                                .unwrap_or("mlx");
                            let prec = pool
                                .and_then(|p| p.get("precision"))
                                .and_then(|x| x.as_str())
                                .unwrap_or("unknown");
                            let rep = pool
                                .and_then(|p| p.get("replicas"))
                                .and_then(|x| x.as_u64())
                                .unwrap_or(1);
                            let ctx = pool
                                .and_then(|p| p.get("context_window"))
                                .and_then(|x| x.as_u64())
                                .unwrap_or(0);
                            (
                                format!("{id} ({mode})"),
                                format!("replicas={rep} precision={prec} ctx={ctx} ({ms}ms)"),
                            )
                        } else {
                            (
                                "HTTP 200 (no model loaded)".into(),
                                format!("Responded in {ms}ms"),
                            )
                        }
                    }
                    "litellm-proxy" => {
                        if let Ok(v) = serde_json::from_str::<Value>(&body) {
                            let st = v
                                .get("status")
                                .and_then(|x| x.as_str())
                                .unwrap_or("healthy");
                            let db = v.get("db").and_then(|x| x.as_str()).unwrap_or("ok");
                            (format!("{st} (db {db})"), format!("HTTP 200 in {ms}ms"))
                        } else {
                            ("healthy (db ok)".into(), format!("HTTP 200 in {ms}ms"))
                        }
                    }
                    "prometheus" => {
                        let msg = body.lines().next().unwrap_or("Ready").trim();
                        (
                            if msg.is_empty() {
                                "Ready".into()
                            } else {
                                msg.to_string()
                            },
                            format!("HTTP 200 in {ms}ms"),
                        )
                    }
                    _ => (
                        "MCP proxy v1 healthy".into(),
                        format!("Loopback responding in {ms}ms"),
                    ),
                };
                LiveServiceProbeView {
                    service_id: service_id.into(),
                    label: label.into(),
                    endpoint,
                    ok: true,
                    status_text,
                    detail,
                    latency_ms: Some(ms),
                    checked_wall_s,
                }
            }
            Err(e) => LiveServiceProbeView {
                service_id: service_id.into(),
                label: label.into(),
                endpoint,
                ok: false,
                status_text: if service_id == "cockpit-mcp" {
                    "Not listening".into()
                } else {
                    "Offline".into()
                },
                detail: if service_id == "cockpit-mcp" {
                    "HTTP listener inactive (start daemon with ULTRA_BIND_HTTP=1)".into()
                } else {
                    e.to_string()
                },
                latency_ms: None,
                checked_wall_s,
            },
        }
    }
}

impl Default for GcpHttpClient {
    fn default() -> Self {
        Self::new()
    }
}

/// Zero-spawn GCP project resolution reading `~/.config/gcloud/active_config` + configuration INI (~15 us).
pub fn resolve_gcp_project_fast(explicit: Option<&str>) -> Option<String> {
    resolve_gcp_project_for_config(explicit, None)
}

/// Resolve a GCP project for a specific named `gcloud` configuration (or active default when `None`).
pub fn resolve_gcp_project_for_config(
    explicit: Option<&str>,
    gcloud_config: Option<&str>,
) -> Option<String> {
    if let Some(p) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(p.to_string());
    }
    let named_cfg = gcloud_config.map(str::trim).filter(|s| !s.is_empty());
    if named_cfg.is_none() {
        for env_key in ["CLOUDSDK_CORE_PROJECT", "GOOGLE_CLOUD_PROJECT"] {
            if let Ok(v) = std::env::var(env_key) {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let gcloud_dir = home.join(".config/gcloud");
    let cfg_name = match named_cfg {
        Some(c) => c.to_string(),
        None => std::fs::read_to_string(gcloud_dir.join("active_config"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "default".to_string()),
    };
    let cfg_path = gcloud_dir
        .join("configurations")
        .join(format!("config_{cfg_name}"));
    let ini = std::fs::read_to_string(cfg_path).ok()?;
    parse_gcloud_ini_project(&ini)
}

pub fn parse_gcloud_ini_project(ini: &str) -> Option<String> {
    let mut in_core = false;
    for raw in ini.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_core = line == "[core]";
            continue;
        }
        if in_core
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == "project"
        {
            let val = v.trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

pub fn parse_service_usage_batch(v: &Value) -> (bool, bool, bool) {
    let mut colab = false;
    let mut notebook = false;
    let mut budgets = false;
    if let Some(arr) = v.get("services").and_then(|s| s.as_array()) {
        for svc in arr {
            let enabled = svc.get("state").and_then(|s| s.as_str()) == Some("ENABLED");
            if !enabled {
                continue;
            }
            let name = svc
                .get("name")
                .and_then(|x| x.as_str())
                .or_else(|| svc.pointer("/config/name").and_then(|x| x.as_str()))
                .unwrap_or("");
            if name.ends_with("/colaboratory.googleapis.com")
                || name == "colaboratory.googleapis.com"
            {
                colab = true;
            } else if name.ends_with("/notebook.googleapis.com") || name == "notebook.googleapis.com"
            {
                notebook = true;
            } else if name.ends_with("/billingbudgets.googleapis.com")
                || name == "billingbudgets.googleapis.com"
            {
                budgets = true;
            }
        }
    }
    (colab, notebook, budgets)
}

pub fn parse_budgets_note(v: &Value) -> Option<String> {
    let arr = v.get("budgets").and_then(|b| b.as_array())?;
    if arr.len() == 1
        && let Some(units) = arr[0]
            .pointer("/amount/specifiedAmount/units")
            .and_then(|u| u.as_str())
    {
        return Some(format!("1 budget (${units})"));
    }
    Some(format!("{} budgets", arr.len()))
}

fn usd_str_or_val_to_micros(val: Option<&Value>) -> Result<i64, String> {
    let Some(v) = val else {
        return Ok(0);
    };
    if v.is_null() {
        return Ok(0);
    }
    if let Some(n) = v.as_f64() {
        return Ok((n * 1_000_000.0).round() as i64);
    }
    if let Some(i) = v.as_i64() {
        return Ok(i.saturating_mul(1_000_000));
    }
    if let Some(s) = v.as_str() {
        let t = s.trim();
        if t.is_empty() {
            return Ok(0);
        }
        let parsed = t
            .parse::<f64>()
            .map_err(|e| format!("invalid USD number '{t}': {e}"))?;
        return Ok((parsed * 1_000_000.0).round() as i64);
    }
    Err("unsupported JSON type for BigQuery USD field".into())
}

fn bq_cell<'a>(
    row: &'a Value,
    col_idx: &HashMap<&str, usize>,
    name: &str,
) -> Option<&'a Value> {
    let idx = *col_idx.get(name)?;
    row.get("f")?.as_array()?.get(idx)?.get("v")
}

/// Pure parser for BigQuery REST `jobs.query` JSON response (`schema.fields` + `rows[].f[].v`).
pub fn parse_bq_rest_response(
    body: &Value,
    invoice_month_fallback: &str,
    source_label: &str,
    observed_wall_s: i64,
) -> Result<GcpBillingView, String> {
    let fields = body
        .pointer("/schema/fields")
        .and_then(|f| f.as_array())
        .ok_or_else(|| "missing schema.fields in BigQuery REST response".to_string())?;
    let mut col_idx = HashMap::new();
    for (idx, field) in fields.iter().enumerate() {
        if let Some(name) = field.get("name").and_then(|n| n.as_str()) {
            col_idx.insert(name, idx);
        }
    }

    let Some(rows) = body.get("rows").and_then(|r| r.as_array()) else {
        return Ok(GcpBillingView {
            observed_wall_s: Some(observed_wall_s),
            invoice_month: invoice_month_fallback.to_string(),
            latest_export_time: None,
            gross_uusd: MicroUsd::ZERO,
            credits_uusd: 0,
            net_uusd: 0,
            hourly_gross_uusd: MicroUsd::ZERO,
            source_label: source_label.to_string(),
            top_services: Vec::new(),
            error: None,
        });
    };

    if rows.is_empty() {
        return Ok(GcpBillingView {
            observed_wall_s: Some(observed_wall_s),
            invoice_month: invoice_month_fallback.to_string(),
            latest_export_time: None,
            gross_uusd: MicroUsd::ZERO,
            credits_uusd: 0,
            net_uusd: 0,
            hourly_gross_uusd: MicroUsd::ZERO,
            source_label: source_label.to_string(),
            top_services: Vec::new(),
            error: None,
        });
    }

    let first = &rows[0];
    let invoice_month = bq_cell(first, &col_idx, "invoice_month")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(invoice_month_fallback)
        .to_string();
    let latest_export_time = bq_cell(first, &col_idx, "latest_export_time")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let gross_i64 = usd_str_or_val_to_micros(bq_cell(first, &col_idx, "total_gross_usd"))?.max(0);
    let credits_i64 = usd_str_or_val_to_micros(bq_cell(first, &col_idx, "total_credits_usd"))?;
    let hourly_i64 = usd_str_or_val_to_micros(bq_cell(first, &col_idx, "hourly_gross_usd"))?.max(0);
    let net_i64 = gross_i64.saturating_add(credits_i64);

    let mut top_services = Vec::new();
    for r in rows {
        let Some(svc_name) = bq_cell(r, &col_idx, "service_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let proj = bq_cell(r, &col_idx, "project_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let svc_gross = usd_str_or_val_to_micros(bq_cell(r, &col_idx, "svc_gross_usd"))?.max(0);
        let svc_credits = usd_str_or_val_to_micros(bq_cell(r, &col_idx, "svc_credits_usd"))?;
        if svc_gross == 0 && svc_credits == 0 && top_services.len() >= 5 {
            continue;
        }
        top_services.push(GcpServiceSpendView {
            service_name: svc_name.to_string(),
            project_id: proj,
            gross_uusd: MicroUsd(svc_gross),
            credits_uusd: svc_credits,
        });
    }

    Ok(GcpBillingView {
        observed_wall_s: Some(observed_wall_s),
        invoice_month,
        latest_export_time,
        gross_uusd: MicroUsd(gross_i64),
        credits_uusd: credits_i64,
        net_uusd: net_i64,
        hourly_gross_uusd: MicroUsd(hourly_i64),
        source_label: source_label.to_string(),
        top_services,
        error: None,
    })
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

fn format_utc_ts(unix_s: i64) -> String {
    let days = unix_s.div_euclid(86_400);
    let rem = unix_s.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let hh = rem / 3_600;
    let mm = (rem % 3_600) / 60;
    let ss = rem % 60;
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02} UTC")
}

/// Deterministic UTC date/timestamp bounds (quantized to 5-min window) so BigQuery `useQueryCache` hits.
pub fn utc_bq_cache_bounds(now_wall_s: i64) -> (String, String, String) {
    let (y, m, _) = civil_from_days(now_wall_s.div_euclid(86_400));
    let inv_month = format!("{y:04}{m:02}");
    let part_days = now_wall_s.div_euclid(86_400).saturating_sub(40);
    let (py, pm, pd) = civil_from_days(part_days);
    let part_cutoff = format!("{py:04}-{pm:02}-{pd:02} 00:00:00 UTC");
    let quantized_hourly = ((now_wall_s.saturating_sub(3_600)) / 300) * 300;
    let hourly_cutoff = format_utc_ts(quantized_hourly);
    (inv_month, part_cutoff, hourly_cutoff)
}

fn now_wall_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gcloud_ini_and_service_usage_batch() {
        let ini = "\
[core]
account = user@example.com
project = my-ai-searcher-1681174227601
disable_usage_reporting = True
";
        assert_eq!(
            parse_gcloud_ini_project(ini).as_deref(),
            Some("my-ai-searcher-1681174227601")
        );

        let su = json!({
            "services": [
                {"name": "projects/p/services/colaboratory.googleapis.com", "state": "ENABLED"},
                {"name": "projects/p/services/notebook.googleapis.com", "state": "ENABLED"},
                {"name": "projects/p/services/billingbudgets.googleapis.com", "state": "DISABLED"}
            ]
        });
        assert_eq!(parse_service_usage_batch(&su), (true, true, false));
    }

    #[test]
    fn parses_bq_rest_jobs_query_rows() {
        let rest = json!({
            "jobComplete": true,
            "schema": {
                "fields": [
                    {"name": "invoice_month"},
                    {"name": "total_gross_usd"},
                    {"name": "total_credits_usd"},
                    {"name": "hourly_gross_usd"},
                    {"name": "latest_export_time"},
                    {"name": "service_name"},
                    {"name": "project_id"},
                    {"name": "svc_gross_usd"},
                    {"name": "svc_credits_usd"}
                ]
            },
            "rows": [
                {
                    "f": [
                        {"v": "202612"},
                        {"v": "1.201579"},
                        {"v": "-1.202006"},
                        {"v": "-4.27E-4"},
                        {"v": "2026-12-14 12:00:00"},
                        {"v": "Artifact Registry"},
                        {"v": "my-ai-searcher-1681174227601"},
                        {"v": "1.182535"},
                        {"v": "-1.182961"}
                    ]
                }
            ]
        });
        let parsed =
            parse_bq_rest_response(&rest, "202612", "BigQuery REST HTTP/2", 1_797_000_000).unwrap();
        assert_eq!(parsed.gross_uusd.0, 1_201_579);
        assert_eq!(parsed.credits_uusd, -1_202_006);
        assert_eq!(parsed.net_uusd, -427);
        assert_eq!(parsed.hourly_gross_uusd.0, 0);
        assert_eq!(parsed.top_services.len(), 1);
        assert_eq!(parsed.top_services[0].service_name, "Artifact Registry");
    }
}
