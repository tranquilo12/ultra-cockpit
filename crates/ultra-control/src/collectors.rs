//! Live read-only telemetry collectors running inside `ultra-daemon`.
//!
//! Strictly read-only: never modifies cloud APIs, never bypasses UI controls,
//! and never reads or logs raw OAuth tokens or API keys.

use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const AGY_FRESH_TTL: Duration = Duration::from_secs(30);
static AGY_CACHE: OnceLock<RwLock<Option<(Instant, AgyQuotaSample)>>> = OnceLock::new();
static AGY_FLIGHT: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

/// Live `agy usage --json` sample paired with the hashed email digest from `agy login --status`.
#[derive(Debug, Clone)]
pub struct AgyQuotaSample {
    pub view: AgyQuotaView,
    pub account_email_hash: Option<String>,
}

use serde_json::Value;
use tokio::process::Command;
use tokio::sync::{Notify, watch};
use tokio::time::timeout;
use tracing::info;
use ultra_contract::{
    AccountProfileView, AgyQuotaView, ColabApiStatusView, DEFAULT_PROFILE_ID, GateStatus,
    GcpBillingView, GcpServiceSpendView, LiveServiceProbeView,
};
use ultra_domain::{LeaseState, MicroUsd, MilliCu};
use ultra_gates::cached_agy_version;
use ultra_gates::probes::{
    parse_agy_login_status_email_hash, parse_agy_usage_json, probe_local_services,
};
use ultra_gates::run_host_doctor;

use crate::gcp_http::{GcpHttpClient, resolve_gcp_project_fast};
use crate::runtime::{DaemonHandle, TypedTelemetry};

const DEFAULT_GCP_PROJECT: &str = "my-ai-searcher-1681174227601";
const DEFAULT_BQ_TABLE: &str =
    "my-ai-searcher-1681174227601.billing_export.gcp_billing_export_v1_015890_9E4CE8_BAABD3";

#[derive(Debug, Clone)]
pub struct CollectorConfig {
    pub disabled: bool,
    pub gcp_project: Option<String>,
    pub bq_billing_table: Option<String>,
}

impl CollectorConfig {
    pub fn from_env() -> Self {
        let disabled = std::env::var("ULTRA_DISABLE_COLLECTORS").as_deref() == Ok("1");
        let gcp_project = std::env::var("ULTRA_GCP_PROJECT")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let bq_billing_table = std::env::var("ULTRA_BQ_BILLING_TABLE")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            disabled,
            gcp_project,
            bq_billing_table,
        }
    }
}

fn now_wall_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

async fn run_cmd_stdout(
    program: &str,
    args: &[&str],
    max_wait: Duration,
) -> Result<String, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = timeout(max_wait, cmd.output())
        .await
        .map_err(|_| format!("{program} timed out after {}s", max_wait.as_secs()))?
        .map_err(|e| format!("{program} spawn error: {e}"))?;
    if !out.status.success() {
        // Process diagnostics can contain account identifiers and credential material.
        return Err(format!("{program} exited {}", out.status));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn usd_value_to_micros(val: Option<&Value>) -> Result<i64, String> {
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
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Ok(0);
        }
        let parsed = trimmed
            .parse::<f64>()
            .map_err(|e| format!("invalid USD number '{trimmed}': {e}"))?;
        return Ok((parsed * 1_000_000.0).round() as i64);
    }
    Err("unsupported JSON type for USD amount".to_string())
}

/// Pure parser for BigQuery `bq query --format=json` rows.
pub fn parse_bq_billing_json(
    raw: &str,
    invoice_month_fallback: &str,
    source_label: &str,
    observed_wall_s: i64,
) -> Result<GcpBillingView, String> {
    let start = raw
        .find('[')
        .ok_or_else(|| "no JSON array found in bq query output".to_string())?;
    let end = raw
        .rfind(']')
        .ok_or_else(|| "unterminated JSON array in bq query output".to_string())?;
    let rows: Vec<Value> = serde_json::from_str(&raw[start..=end])
        .map_err(|e| format!("invalid BigQuery JSON: {e}"))?;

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
    let invoice_month = first
        .get("invoice_month")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(invoice_month_fallback)
        .to_string();
    let latest_export_time = first
        .get("latest_export_time")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let gross_i64 = usd_value_to_micros(first.get("total_gross_usd"))?.max(0);
    let credits_i64 = usd_value_to_micros(first.get("total_credits_usd"))?;
    let hourly_i64 = usd_value_to_micros(first.get("hourly_gross_usd"))?.max(0);
    let net_i64 = gross_i64.saturating_add(credits_i64);

    let mut top_services = Vec::new();
    for r in rows {
        let Some(svc_name) = r
            .get("service_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let proj = r
            .get("project_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let svc_gross = usd_value_to_micros(r.get("svc_gross_usd"))?.max(0);
        let svc_credits = usd_value_to_micros(r.get("svc_credits_usd"))?;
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

pub async fn resolve_gcp_project(cfg: &CollectorConfig) -> String {
    if let Some(fast) = resolve_gcp_project_fast(cfg.gcp_project.as_deref()) {
        return fast;
    }
    if let Ok(out) = run_cmd_stdout(
        "gcloud",
        &["--quiet", "config", "get-value", "core/project"],
        Duration::from_secs(6),
    )
    .await
    {
        let p = out.lines().next().unwrap_or("").trim().to_string();
        if !p.is_empty() && p != "(unset)" {
            return p;
        }
    }
    DEFAULT_GCP_PROJECT.to_string()
}

pub async fn discover_bq_billing_table(project: &str, explicit: Option<&str>) -> String {
    if let Some(t) = explicit {
        return t.to_string();
    }
    let http_discovered = GcpHttpClient::shared().discover_bq_table(project, "").await;
    if !http_discovered.is_empty() {
        return http_discovered;
    }
    if let Ok(out) = run_cmd_stdout(
        "bq",
        &[
            "--quiet",
            "--headless",
            "--format=json",
            &format!("--project_id={project}"),
            "ls",
            "billing_export",
        ],
        Duration::from_secs(10),
    )
    .await
        && let (Some(s), Some(e)) = (out.find('['), out.rfind(']'))
        && let Ok(arr) = serde_json::from_str::<Vec<Value>>(&out[s..=e])
    {
        for item in arr {
            if let Some(tid) = item
                .pointer("/tableReference/tableId")
                .and_then(|v| v.as_str())
                && tid.starts_with("gcp_billing_export_v1_")
            {
                return format!("{project}.billing_export.{tid}");
            }
        }
    }
    DEFAULT_BQ_TABLE.to_string()
}

pub async fn collect_agy_login_email_hash() -> Option<String> {
    match run_cmd_stdout("agy", &["login", "--status"], Duration::from_secs(6)).await {
        Ok(raw) => parse_agy_login_status_email_hash(&raw),
        Err(_) => None,
    }
}

pub async fn collect_agy_quota_sample(bypass_cache: bool) -> AgyQuotaSample {
    let cache = AGY_CACHE.get_or_init(|| RwLock::new(None));
    if !bypass_cache
        && let Ok(guard) = cache.read()
        && let Some((ts, ref cached)) = *guard
        && ts.elapsed() < AGY_FRESH_TTL
        && cached.view.ok
    {
        let mut fresh = cached.clone();
        fresh.view.observed_wall_s = Some(now_wall_s());
        return fresh;
    }

    let flight = AGY_FLIGHT.get_or_init(|| tokio::sync::Mutex::new(()));
    let _flight_guard = flight.lock().await;
    if !bypass_cache
        && let Ok(guard) = cache.read()
        && let Some((ts, ref cached)) = *guard
        && ts.elapsed() < AGY_FRESH_TTL
        && cached.view.ok
    {
        let mut fresh = cached.clone();
        fresh.view.observed_wall_s = Some(now_wall_s());
        return fresh;
    }

    let now = now_wall_s();
    let version = match tokio::task::spawn_blocking(cached_agy_version).await {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            return AgyQuotaSample {
                view: AgyQuotaView {
                    observed_wall_s: Some(now),
                    cli_version: "unavailable".into(),
                    ok: false,
                    summary_label: "agy CLI unavailable".into(),
                    buckets: Vec::new(),
                    error: Some(e),
                },
                account_email_hash: None,
            };
        }
        Err(e) => {
            return AgyQuotaSample {
                view: AgyQuotaView {
                    observed_wall_s: Some(now),
                    cli_version: "unavailable".into(),
                    ok: false,
                    summary_label: "agy CLI unavailable".into(),
                    buckets: Vec::new(),
                    error: Some(e.to_string()),
                },
                account_email_hash: None,
            };
        }
    };
    let (usage_res, account_email_hash) = tokio::join!(
        run_cmd_stdout("agy", &["usage", "--json"], Duration::from_secs(15)),
        collect_agy_login_email_hash(),
    );
    let view = match usage_res {
        Ok(raw) => match parse_agy_usage_json(&raw, &version, now) {
            Ok(view) => view,
            Err(e) => AgyQuotaView {
                observed_wall_s: Some(now),
                cli_version: version,
                ok: false,
                summary_label: "agy usage parse failed".into(),
                buckets: Vec::new(),
                error: Some(e),
            },
        },
        Err(e) => AgyQuotaView {
            observed_wall_s: Some(now),
            cli_version: version,
            ok: false,
            summary_label: "agy usage failed".into(),
            buckets: Vec::new(),
            error: Some(e),
        },
    };
    let sample = AgyQuotaSample {
        view,
        account_email_hash,
    };
    if sample.view.ok
        && let Ok(mut guard) = cache.write()
    {
        *guard = Some((Instant::now(), sample.clone()));
    }
    sample
}

pub async fn collect_agy_quota() -> AgyQuotaView {
    collect_agy_quota_sample(false).await.view
}

pub async fn collect_gcp_billing(project: &str, table: &str) -> GcpBillingView {
    let now = now_wall_s();
    match GcpHttpClient::shared()
        .collect_gcp_billing(project, table)
        .await
    {
        Ok(view) => return view,
        Err(rest_err) => {
            tracing::debug!(%rest_err, "BigQuery REST fallback to bq CLI");
        }
    }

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
           WHERE _PARTITIONTIME >= TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 40 DAY)
             AND invoice.month = FORMAT_DATE('%Y%m', CURRENT_DATE())
         ),
         hourly AS (
           SELECT ROUND(IFNULL(SUM(cost), 0), 6) AS hourly_gross_usd
           FROM base
           WHERE usage_start_time >= TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 1 HOUR)
         ),
         totals AS (
           SELECT
             ANY_VALUE(invoice_month) AS invoice_month,
             ROUND(IFNULL(SUM(cost), 0), 6) AS total_gross_usd,
             ROUND(IFNULL(SUM(credit_amount), 0), 6) AS total_credits_usd,
             MAX(CAST(export_time AS STRING)) AS latest_export_time
           FROM base
         )
         SELECT
           COALESCE(t.invoice_month, FORMAT_DATE('%Y%m', CURRENT_DATE())) AS invoice_month,
           IFNULL(t.total_gross_usd, 0) AS total_gross_usd,
           IFNULL(t.total_credits_usd, 0) AS total_credits_usd,
           IFNULL(h.hourly_gross_usd, 0) AS hourly_gross_usd,
           t.latest_export_time AS latest_export_time,
           b.service_name AS service_name,
           b.project_id AS project_id,
           ROUND(SUM(b.cost), 6) AS svc_gross_usd,
           ROUND(SUM(b.credit_amount), 6) AS svc_credits_usd
         FROM totals t
         CROSS JOIN hourly h
         LEFT JOIN base b ON TRUE
         GROUP BY invoice_month, total_gross_usd, total_credits_usd, hourly_gross_usd, latest_export_time, service_name, project_id
         ORDER BY svc_gross_usd DESC
         LIMIT 15"
    );

    let proj_flag = format!("--project_id={project}");
    let args = [
        "--quiet",
        "--headless",
        "--format=json",
        &proj_flag,
        "query",
        "--use_legacy_sql=false",
        &sql,
    ];
    match run_cmd_stdout("bq", &args, Duration::from_secs(25)).await {
        Ok(raw) => match parse_bq_billing_json(&raw, "current", "BigQuery export", now) {
            Ok(view) => view,
            Err(e) => GcpBillingView {
                observed_wall_s: Some(now),
                invoice_month: "error".into(),
                latest_export_time: None,
                gross_uusd: MicroUsd::ZERO,
                credits_uusd: 0,
                net_uusd: 0,
                hourly_gross_uusd: MicroUsd::ZERO,
                source_label: "BigQuery export (parse error)".into(),
                top_services: Vec::new(),
                error: Some(e),
            },
        },
        Err(e) => GcpBillingView {
            observed_wall_s: Some(now),
            invoice_month: "error".into(),
            latest_export_time: None,
            gross_uusd: MicroUsd::ZERO,
            credits_uusd: 0,
            net_uusd: 0,
            hourly_gross_uusd: MicroUsd::ZERO,
            source_label: "BigQuery export (unavailable)".into(),
            top_services: Vec::new(),
            error: Some(e),
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColabUsageReading {
    pub balance_mcu: MilliCu,
    pub rate_mcu_h: MilliCu,
    pub active_assignments: u32,
}

/// Floor a finite, non-negative CU value to whole mCU using exact decimal conversion.
pub fn floor_cu_to_mcu(cu: f64) -> Option<MilliCu> {
    ultra_domain::floor_cu_to_mcu(cu).ok()
}

/// Ceil a finite, non-negative CU/h rate to whole mCU/h using exact decimal conversion.
pub fn ceil_rate_to_mcu_h(rate: f64) -> Option<MilliCu> {
    ultra_domain::ceil_rate_to_mcu_h(rate).ok()
}

/// Pure parser for official `google-colab-cli` `colab usage` output.
pub fn parse_colab_usage_output(raw: &str) -> Result<ColabUsageReading, String> {
    fn field<'a>(raw: &'a str, label: &str) -> Result<&'a str, String> {
        let mut fields = raw.lines().filter_map(|s| s.trim().strip_prefix(label));
        let value = fields.next().ok_or_else(|| format!("missing {label}"))?;
        if fields.next().is_some() {
            return Err(format!("duplicate {label}"));
        }
        Ok(value.trim())
    }
    fn amount(text: &str, unit: &str) -> Option<MilliCu> {
        let number = text.strip_suffix(unit)?;
        let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
        if whole.is_empty()
            || number.ends_with('.')
            || fraction.len() > 3
            || !whole
                .bytes()
                .chain(fraction.bytes())
                .all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let milli = format!("{fraction:0<3}").parse::<i64>().ok()?;
        Some(MilliCu(
            whole
                .parse::<i64>()
                .ok()?
                .checked_mul(1000)?
                .checked_add(milli)?,
        ))
    }

    let count = field(raw, "Active assignments:")?;
    if !count.bytes().all(|b| b.is_ascii_digit()) {
        return Err("invalid assignments".into());
    }
    Ok(ColabUsageReading {
        balance_mcu: amount(field(raw, "Current balance:")?, " compute units")
            .ok_or("invalid balance")?,
        rate_mcu_h: amount(field(raw, "Usage rate:")?, "/hr").ok_or("invalid rate")?,
        active_assignments: count.parse().map_err(|_| "invalid assignments")?,
    })
}

/// Resolve `colab` / `google-colab-cli` binary from `PATH` or `~/.local/bin/colab`.
pub(crate) fn resolve_colab_bin() -> Option<String> {
    if let Some(path_var) = std::env::var_os("PATH") {
        for name in ["colab", "google-colab-cli"] {
            if let Some(found) = std::env::split_paths(&path_var)
                .map(|d| d.join(name))
                .find(|p| p.is_file())
            {
                return Some(found.to_string_lossy().into_owned());
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
        for rel in [".local/bin/colab", ".local/bin/google-colab-cli"] {
            let candidate = home.join(rel);
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// Project service enablement is independent of the user's Colab account.
pub async fn collect_colab_api_status(project: &str) -> ColabApiStatusView {
    let meta = GcpHttpClient::shared()
        .collect_service_metadata(project)
        .await
        .ok();
    ColabApiStatusView {
        project_id: project.into(),
        colaboratory_enabled: meta.as_ref().is_some_and(|m| m.colaboratory_enabled),
        notebook_enabled: meta.as_ref().is_some_and(|m| m.notebook_enabled),
        billing_budgets_enabled: meta.as_ref().is_some_and(|m| m.billing_budgets_enabled),
        colab_cli_installed: resolve_colab_bin().is_some(),
        checked_wall_s: meta.as_ref().map(|_| now_wall_s()),
        summary: meta.map_or_else(
            || "Project service status unavailable".into(),
            |m| {
                m.budget_note
                    .unwrap_or_else(|| "Project service status only".into())
            },
        ),
        ..Default::default()
    }
}

pub async fn collect_local_services() -> Vec<LiveServiceProbeView> {
    let svcs = GcpHttpClient::shared().probe_local_services_async().await;
    if svcs.is_empty() {
        tokio::task::spawn_blocking(probe_local_services)
            .await
            .unwrap_or_default()
    } else {
        svcs
    }
}

#[derive(Default)]
struct SyncLogState {
    agy_ok: Option<bool>,
    gcp_ok: Option<bool>,
    g12_recorded: bool,
}

async fn run_fast_cycle(daemon: &DaemonHandle) {
    let (doctor_res, svcs) = tokio::join!(
        tokio::task::spawn_blocking(run_host_doctor),
        collect_local_services(),
    );
    if let Ok(doc) = doctor_res {
        daemon.update_doctor(doc).await;
    }
    let now = now_wall_s();
    let all_up = !svcs.is_empty() && svcs.iter().all(|s| s.ok);
    if let Ok(json) = serde_json::to_string(&svcs) {
        daemon
            .apply_telemetry_typed(TypedTelemetry::LocalServices(svcs), now, all_up, json, None)
            .await;
    }
}

async fn apply_agy_sample(
    daemon: &DaemonHandle,
    sample: AgyQuotaSample,
    state: &mut SyncLogState,
) {
    let view = sample.view;
    let now = view.observed_wall_s.unwrap_or_else(now_wall_s);
    let note = if state.agy_ok != Some(view.ok) {
        state.agy_ok = Some(view.ok);
        Some(if view.ok {
            format!("Live Agy quota synced: {}", view.summary_label)
        } else {
            format!(
                "Live Agy quota failed: {}",
                view.error.as_deref().unwrap_or("unknown error")
            )
        })
    } else {
        None
    };
    let ok = view.ok;
    let cli_version = view.cli_version.clone();
    let summary_label = view.summary_label.clone();
    let bucket_count = view.buckets.len();
    if let Ok(json) = serde_json::to_string(&view) {
        daemon
            .apply_telemetry_typed(
                TypedTelemetry::AgyQuota {
                    view,
                    account_email_hash: sample.account_email_hash,
                },
                now,
                ok,
                json,
                note,
            )
            .await;
    }
    if ok && !state.g12_recorded {
        state.g12_recorded = true;
        let _ = daemon
            .record_gate_internal(
                "G12",
                GateStatus::Pass,
                format!("agy {cli_version}: {summary_label}"),
                format!("Unmodified agy CLI live quota poll ({bucket_count} buckets)."),
            )
            .await;
    }
}

async fn apply_billing_view(
    daemon: &DaemonHandle,
    billing: GcpBillingView,
    state: &mut SyncLogState,
) {
    let b_ok = billing.error.is_none();
    let b_now = billing.observed_wall_s.unwrap_or_else(now_wall_s);
    let b_note = if state.gcp_ok != Some(b_ok) {
        state.gcp_ok = Some(b_ok);
        Some(if b_ok {
            format!(
                "BigQuery billing synced ({}): {} gross ({})",
                billing.invoice_month,
                billing.gross_uusd.format_usd(),
                if billing.net_uusd <= 0 {
                    "$0.00 net".to_string()
                } else {
                    format!("{} net", MicroUsd(billing.net_uusd).format_usd())
                }
            )
        } else {
            format!(
                "BigQuery billing query failed: {}",
                billing.error.as_deref().unwrap_or("unknown error")
            )
        })
    } else {
        None
    };
    if let Ok(json) = serde_json::to_string(&billing) {
        daemon
            .apply_telemetry_typed(
                TypedTelemetry::GcpBilling(billing),
                b_now,
                b_ok,
                json,
                b_note,
            )
            .await;
    }
}

/// The scheduled account check.
pub async fn collect_account(daemon: &DaemonHandle) {
    collect_all_accounts(daemon).await;
}

/// Poll all enabled Google AI Ultra accounts in parallel using isolated per-account Keychain slots.
pub(crate) async fn collect_all_accounts(daemon: &DaemonHandle) {
    // Coalesce a button press with a scheduled multi-account check.
    static FLIGHT: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    let lock = FLIGHT.get_or_init(Default::default);
    let Ok(_guard) = lock.try_lock() else {
        drop(lock.lock().await);
        return;
    };
    let profiles: Vec<AccountProfileView> = daemon
        .latest_snapshot_arc()
        .accounts
        .iter()
        .filter(|a| a.profile.enabled)
        .map(|a| a.profile.clone())
        .collect();
    // With provider access each check goes through it, and only through it. It pins the Google
    // account of the profile and finds a removed runtime that appeared again.
    if daemon.provider().is_some() {
        let mut set = tokio::task::JoinSet::new();
        for profile in profiles {
            let daemon = daemon.clone();
            set.spawn(async move {
                let id = profile.profile_id;
                if let Err(error) = crate::orchestrator::observe_profile(&daemon, &id).await {
                    tracing::warn!(profile_id = %id, %error, "account check failed");
                }
            });
        }
        while set.join_next().await.is_some() {}
        return;
    }
    if profiles.is_empty() {
        let check = crate::monitor::collect(now_wall_s()).await;
        if !daemon.record_colab(check).await {
            tracing::warn!("Colab ledger update failed");
        }
        return;
    }
    let at = now_wall_s();
    let mut set = tokio::task::JoinSet::new();
    for profile in profiles {
        set.spawn(async move {
            let pid = profile.profile_id.clone();
            let (check, email_hash) =
                crate::monitor::collect_for_account_with_email(&profile, at).await;
            (pid, check, email_hash)
        });
    }
    while let Some(res) = set.join_next().await {
        if let Ok((pid, check, email_hash)) = res {
            if let Some(ref eh) = email_hash {
                let _ = daemon.record_account_email_hash(&pid, eh).await;
            }
            if !daemon.record_colab_for_profile(&pid, check).await {
                tracing::warn!(profile_id = %pid, "Colab ledger update failed");
            }
        }
    }
}

/// Poll a single configured account by `profile_id`.
pub(crate) async fn collect_single_account(daemon: &DaemonHandle, profile_id: &str) -> bool {
    let profile = daemon
        .latest_snapshot_arc()
        .accounts
        .iter()
        .find(|a| a.profile.profile_id == profile_id)
        .map(|a| a.profile.clone());
    let Some(profile) = profile else {
        return false;
    };
    // With provider access each check goes through it, as for all accounts together.
    if daemon.provider().is_some() {
        return crate::orchestrator::observe_profile(daemon, profile_id)
            .await
            .inspect_err(|error| tracing::warn!(profile_id, %error, "account check failed"))
            .is_ok();
    }
    let (check, email_hash) =
        crate::monitor::collect_for_account_with_email(&profile, now_wall_s()).await;
    if let Some(ref eh) = email_hash {
        let _ = daemon
            .record_account_email_hash(&profile.profile_id, eh)
            .await;
    }
    daemon
        .record_colab_for_profile(&profile.profile_id, check)
        .await
}

async fn collect_secondary_accounts_gcp(daemon: &DaemonHandle) {
    let profiles: Vec<AccountProfileView> = daemon
        .latest_snapshot_arc()
        .accounts
        .iter()
        .filter(|a| a.profile.enabled && a.profile.profile_id != DEFAULT_PROFILE_ID)
        .map(|a| a.profile.clone())
        .collect();
    for profile in profiles {
        let Some(proj) = profile.gcp_project_id.clone().or_else(|| {
            profile
                .gcloud_config
                .as_deref()
                .and_then(|cfg| crate::gcp_http::resolve_gcp_project_for_config(None, Some(cfg)))
        }) else {
            continue;
        };
        let cred_id = format!("acct-{}", profile.profile_id);
        let adc_path = profile.adc_credentials_path.as_deref();
        let gcloud_cfg = profile.gcloud_config.as_deref();
        let client = GcpHttpClient::shared();
        if let Ok(meta) = client
            .collect_service_metadata_for(&cred_id, adc_path, gcloud_cfg, &proj)
            .await
        {
            let api_view = ColabApiStatusView {
                project_id: proj.clone(),
                colaboratory_enabled: meta.colaboratory_enabled,
                notebook_enabled: meta.notebook_enabled,
                billing_budgets_enabled: meta.billing_budgets_enabled,
                colab_cli_installed: resolve_colab_bin().is_some(),
                checked_wall_s: Some(now_wall_s()),
                summary: meta
                    .budget_note
                    .unwrap_or_else(|| "Project service status only".into()),
                ..Default::default()
            };
            if let Ok(json) = serde_json::to_string(&api_view) {
                daemon
                    .apply_telemetry_typed(
                        TypedTelemetry::AccountColabApi {
                            profile_id: profile.profile_id.clone(),
                            view: api_view,
                        },
                        now_wall_s(),
                        true,
                        json,
                        None,
                    )
                    .await;
            }
        }
        let table = if let Some(ref explicit_tbl) = profile.bq_billing_table {
            explicit_tbl.clone()
        } else {
            client
                .discover_bq_table_for(&cred_id, adc_path, gcloud_cfg, &proj, "")
                .await
        };
        if !table.is_empty()
            && let Ok(billing) = client
                .collect_gcp_billing_for(&cred_id, adc_path, gcloud_cfg, &proj, &table)
                .await
        {
            let b_now = billing.observed_wall_s.unwrap_or_else(now_wall_s);
            let ok = billing.error.is_none();
            if let Ok(json) = serde_json::to_string(&billing) {
                daemon
                    .apply_telemetry_typed(
                        TypedTelemetry::AccountGcpBilling {
                            profile_id: profile.profile_id.clone(),
                            view: billing,
                        },
                        b_now,
                        ok,
                        json,
                        None,
                    )
                    .await;
            }
        }
    }
}

async fn collect_project_metadata(daemon: &DaemonHandle, project: &str) {
    let view = collect_colab_api_status(project).await;
    let ok = view.checked_wall_s.is_some();
    if let Ok(json) = serde_json::to_string(&view) {
        daemon
            .apply_telemetry_typed(TypedTelemetry::ColabApi(view), now_wall_s(), ok, json, None)
            .await;
    }
}

async fn run_agy_cycle(daemon: &DaemonHandle, state: &mut SyncLogState) {
    let sample = collect_agy_quota_sample(false).await;
    apply_agy_sample(daemon, sample, state).await;
}

async fn run_billing_cycle(
    daemon: &DaemonHandle,
    project: &str,
    bq_table: &str,
    state: &mut SyncLogState,
) {
    let (billing, ()) = tokio::join!(
        collect_gcp_billing(project, bq_table),
        collect_secondary_accounts_gcp(daemon),
    );
    apply_billing_view(daemon, billing, state).await;
}

async fn run_parallel_full_sync(
    daemon: &DaemonHandle,
    project: &str,
    bq_table: &str,
    state: &mut SyncLogState,
) {
    let ((), agy_res, bq_res, (), (), ()) = tokio::join!(
        run_fast_cycle(daemon),
        collect_agy_quota_sample(true),
        collect_gcp_billing(project, bq_table),
        collect_all_accounts(daemon),
        collect_project_metadata(daemon, project),
        collect_secondary_accounts_gcp(daemon),
    );
    apply_agy_sample(daemon, agy_res, state).await;
    apply_billing_view(daemon, bq_res, state).await;
    daemon.mark_sync_completed();
}

async fn wait_shutdown(shutdown: &mut watch::Receiver<bool>) {
    if *shutdown.borrow() {
        return;
    }
    while shutdown.changed().await.is_ok() {
        if *shutdown.borrow() {
            return;
        }
    }
}

/// Long-running daemon collector loop polling local loopback endpoints, `agy usage`,
/// BigQuery billing export, and GCP service status without blocking priority stops.
pub async fn run_telemetry_loop(
    daemon: DaemonHandle,
    cfg: CollectorConfig,
    sync_notify: Arc<Notify>,
    mut shutdown: watch::Receiver<bool>,
) {
    if cfg.disabled {
        info!("live telemetry collectors disabled via ULTRA_DISABLE_COLLECTORS=1");
        return;
    }

    let mut project = String::new();
    let mut bq_table = String::new();
    let mut log_state = SyncLogState::default();

    // Initial startup sync (preemptible on SIGINT): start local/agy probes in parallel with GCP warm_token.
    tokio::select! {
        _ = wait_shutdown(&mut shutdown) => {
            info!("telemetry collectors shutting down during startup sync");
            return;
        }
        _ = async {
            project = resolve_gcp_project(&cfg).await;
            let cfg_tbl = cfg.bq_billing_table.clone();
                let ((), discovered_tbl, (), (), (), ()) = tokio::join!(
                    run_fast_cycle(&daemon),
                    async {
                        let _ = GcpHttpClient::shared().warm_token(&project).await;
                        let tbl = discover_bq_billing_table(&project, cfg_tbl.as_deref()).await;
                        let bq_view = collect_gcp_billing(&project, &tbl).await;
                        apply_billing_view(&daemon, bq_view, &mut SyncLogState::default()).await;
                        tbl
                    },
                    async {
                        let agy = collect_agy_quota_sample(true).await;
                        apply_agy_sample(&daemon, agy, &mut log_state).await;
                    },
                    collect_all_accounts(&daemon),
                    collect_project_metadata(&daemon, &project),
                    collect_secondary_accounts_gcp(&daemon),
                );
            bq_table = discovered_tbl;
            info!(%project, %bq_table, "starting live telemetry collectors (parallel HTTP/2 DAG)");
            daemon.mark_sync_completed();
        } => {}
    }

    let mut fast_tick = tokio::time::interval(Duration::from_secs(60));
    fast_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut agy_tick = tokio::time::interval(Duration::from_secs(120));
    agy_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut colab_tick = tokio::time::interval(Duration::from_secs(20));
    colab_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut billing_tick = tokio::time::interval(Duration::from_secs(300));
    billing_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // Consume immediate first ticks from interval::new.
    let _ = fast_tick.tick().await;
    let _ = agy_tick.tick().await;
    let _ = colab_tick.tick().await;
    let _ = billing_tick.tick().await;

    let mut last_colab_poll = tokio::time::Instant::now();

    loop {
        tokio::select! {
            _ = wait_shutdown(&mut shutdown) => {
                info!("telemetry collectors shutting down cleanly");
                return;
            }
            _ = sync_notify.notified() => {
                tokio::select! {
                    _ = wait_shutdown(&mut shutdown) => {
                        info!("telemetry collectors shutting down during sync");
                        return;
                    }
                    _ = run_parallel_full_sync(&daemon, &project, &bq_table, &mut log_state) => {
                        last_colab_poll = tokio::time::Instant::now();
                    }
                }
            }
            _ = fast_tick.tick() => {
                run_fast_cycle(&daemon).await;
            }
            _ = agy_tick.tick() => {
                tokio::select! {
                    _ = wait_shutdown(&mut shutdown) => {
                        info!("telemetry collectors shutting down cleanly");
                        return;
                    }
                    _ = run_agy_cycle(&daemon, &mut log_state) => {}
                }
            }
            _ = colab_tick.tick() => {
                // Adaptive Colab cadence: 20s when active/stopping/settling, 180s when idle.
                let snap = daemon.latest_snapshot_arc();
                let busy = snap.active_leases.iter().any(|l| {
                    matches!(
                        l.state,
                        LeaseState::Reserved | LeaseState::Starting | LeaseState::Active | LeaseState::StopRequested | LeaseState::Unknown
                    )
                }) || snap.settlement.awaiting_balance_refresh
                    || snap.colab_api.as_ref().is_some_and(|api| api.active_assignments.is_some_and(|n| n > 0)
                        || api.live_rate_mcu_h.is_some_and(|rate| rate.0 > 0))
                    || snap.accounts.iter().any(|a| {
                        a.colab_api.as_ref().is_some_and(|api| {
                            api.active_assignments.is_some_and(|n| n > 0)
                                || api.live_rate_mcu_h.is_some_and(|rate| rate.0 > 0)
                        })
                    });
                let cadence = if busy { Duration::from_secs(20) } else { Duration::from_secs(180) };
                if last_colab_poll.elapsed() >= cadence {
                    last_colab_poll = tokio::time::Instant::now();
                    tokio::select! {
                        _ = wait_shutdown(&mut shutdown) => return,
                        _ = collect_account(&daemon) => {}
                    }
                }
            }
            _ = billing_tick.tick() => {
                tokio::select! {
                    _ = wait_shutdown(&mut shutdown) => {
                        info!("telemetry collectors shutting down cleanly");
                        return;
                    }
                    _ = run_billing_cycle(&daemon, &project, &bq_table, &mut log_state) => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bq_billing_json_including_scientific_notation_and_services() {
        let sample = r#"
[
  {
    "invoice_month": "202612",
    "total_gross_usd": "1.201579",
    "total_credits_usd": "-1.202006",
    "hourly_gross_usd": "-4.27E-4",
    "latest_export_time": "2026-12-13 08:10:15",
    "service_name": "Artifact Registry",
    "project_id": "my-ai-searcher-1681174227601",
    "svc_gross_usd": "1.182535",
    "svc_credits_usd": "-1.182961"
  },
  {
    "invoice_month": "202612",
    "total_gross_usd": "1.201579",
    "total_credits_usd": "-1.202006",
    "hourly_gross_usd": "0.0",
    "latest_export_time": "2026-12-13 08:10:15",
    "service_name": "Gemini API",
    "project_id": "my-ai-searcher-1681174227601",
    "svc_gross_usd": "0.019044",
    "svc_credits_usd": "-0.019045"
  }
]
"#;
        let parsed =
            parse_bq_billing_json(sample, "202612", "BigQuery export", 1_797_000_000).unwrap();
        assert_eq!(parsed.invoice_month, "202612");
        assert_eq!(parsed.gross_uusd.0, 1_201_579);
        assert_eq!(parsed.credits_uusd, -1_202_006);
        assert_eq!(parsed.net_uusd, -427);
        assert_eq!(parsed.hourly_gross_uusd.0, 0);
        assert_eq!(parsed.top_services.len(), 2);
        assert_eq!(parsed.top_services[0].service_name, "Artifact Registry");
        assert_eq!(parsed.top_services[0].gross_uusd.0, 1_182_535);
        assert_eq!(parsed.top_services[1].service_name, "Gemini API");
        assert_eq!(parsed.top_services[1].gross_uusd.0, 19_044);

        let empty =
            parse_bq_billing_json("[]", "202612", "BigQuery export", 1_797_000_000).unwrap();
        assert_eq!(empty.gross_uusd.0, 0);
        assert!(empty.top_services.is_empty());

        let zero_row = parse_bq_billing_json(
            r#"[{"invoice_month":"202612","total_gross_usd":"0","total_credits_usd":"0","hourly_gross_usd":"0","latest_export_time":null,"service_name":null,"project_id":null,"svc_gross_usd":null,"svc_credits_usd":null}]"#,
            "202612",
            "BigQuery export",
            1_797_000_000,
        )
        .unwrap();
        assert_eq!(zero_row.gross_uusd.0, 0);
        assert!(zero_row.top_services.is_empty());

        assert!(parse_bq_billing_json("Access denied", "202612", "BQ", 0).is_err());
    }

    #[test]
    fn conservative_float_conversion_rejects_invalid_values() {
        assert_eq!(floor_cu_to_mcu(123.4569), Some(MilliCu(123_456)));
        assert_eq!(floor_cu_to_mcu(1.001), Some(MilliCu(1_001)));
        assert_eq!(ceil_rate_to_mcu_h(2.5881), Some(MilliCu(2_589)));
        assert_eq!(ceil_rate_to_mcu_h(2.588), Some(MilliCu(2_588)));
        for value in [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            -1.0,
            i64::MAX as f64,
        ] {
            assert_eq!(floor_cu_to_mcu(value), None);
            assert_eq!(ceil_rate_to_mcu_h(value), None);
        }
    }

    #[test]
    fn parses_official_colab_usage_output_and_rejects_bad_payloads() {
        let sample = "\
Current balance: 742.50 compute units
Usage rate: 12.88/hr
Active assignments: 1
";
        let reading = parse_colab_usage_output(sample).unwrap();
        assert_eq!(reading.balance_mcu, MilliCu(742_500));
        assert_eq!(reading.rate_mcu_h, MilliCu(12_880));
        assert_eq!(reading.active_assignments, 1);

        assert!(parse_colab_usage_output("Usage rate: 0.00/hr").is_err());
        assert!(parse_colab_usage_output("Current balance: -5.0 compute units").is_err());
        assert!(parse_colab_usage_output("Current balance: NaN compute units").is_err());
    }
    #[test]
    fn usage_cannot_invent_zero_or_accept_conflicting_fields() {
        let balance = "Current balance: 1.00 compute units";
        let valid = format!("{balance}\nUsage rate: 0.00/hr\nActive assignments: 0");
        assert_eq!(
            parse_colab_usage_output(&valid).unwrap().active_assignments,
            0
        );
        for raw in [
            balance.to_string(),
            format!("{balance}\nUsage rate: 1.00/hr"),
            format!("{balance}\nActive assignments: 0"),
            format!("{valid}\nActive assignments: 1"),
            format!("{valid}\n{balance}"),
            valid.replace("0.00/hr", "NaN/hr"),
            valid.replace("0.00/hr", "-1.00/hr"),
            valid.replace("0.00/hr", "1.5/sec"),
            valid.replace("1.00", "1000000000000000000.00"),
            valid.replace("assignments: 0", "assignments: -1"),
        ] {
            assert!(parse_colab_usage_output(&raw).is_err(), "{raw}");
        }
    }
}
