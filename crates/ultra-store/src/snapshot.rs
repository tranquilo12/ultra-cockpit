use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use rusqlite::{Connection, OpenFlags};
use ultra_contract::{
    AccountAgyStatusView, AccountProfileView, AccountSnapshotView, AdmissionBannerState,
    AgyQuotaView, AllowanceSummaryView, AuditEventView, BenchReceiptView, CockpitSnapshot,
    ColabApiStatusView, DEFAULT_PROFILE_ID, DoctorReport, GateRecordView, GateStatus,
    GcpBillingView, LeaseView, LiveServiceProbeView, OutboxItemView, OwnerBudgetView,
    PROTOCOL_VERSION, SearchHitView, SettlementStatusView, SocketEvidenceState,
};
use ultra_domain::{
    Accelerator, AdmissionPolicy, BenchVerdict, DataTier, FlowCredits, LaneKind, LeaseState,
    MicroUsd, MilliCu, Provenance, Seconds,
};

use crate::StoreError;
use crate::monitor::parse_auth_key;

/// Typed live telemetry cached in daemon memory to bypass JSON serialize/deserialize on every snapshot.
#[derive(Debug, Clone, Default)]
pub struct InMemoryTelemetry {
    pub agy_quota: Option<AgyQuotaView>,
    pub gcp_billing: Option<GcpBillingView>,
    pub local_services: Vec<LiveServiceProbeView>,
    pub colab_api: Option<ColabApiStatusView>,
    pub colab_verified: bool,
    pub colab_storage_error: bool,
    pub account_colab_verified: HashMap<String, bool>,
    pub account_colab_storage_error: HashMap<String, bool>,
    pub account_gcp_billing: HashMap<String, GcpBillingView>,
    pub account_colab_api: HashMap<String, ColabApiStatusView>,
    pub active_agy_profile_id: Option<String>,
    pub account_agy_cache: HashMap<String, AccountAgyStatusView>,
}

/// Short-transaction read-only snapshot reader for `cockpit.db`.
///
/// Opens strictly with `SQLITE_OPEN_READ_ONLY` + `PRAGMA query_only = ON` (NEVER `immutable=1`),
/// executes one brief read transaction, and releases all statements before returning an owned
/// `CockpitSnapshot` so WAL checkpoints are never starved.
pub struct LedgerReader {
    path: PathBuf,
}

impl LedgerReader {
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    pub fn read_snapshot(
        &self,
        snapshot_seq: u64,
        now_wall_s: i64,
        daemon_connected: bool,
        doctor: DoctorReport,
    ) -> Result<CockpitSnapshot, StoreError> {
        let start = Instant::now();
        let conn = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.set_prepared_statement_cache_capacity(32);
        conn.busy_timeout(std::time::Duration::from_millis(50))?;
        conn.pragma_update(None, "query_only", "ON")?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        let _ = conn.pragma_update(None, "mmap_size", 67_108_864i64);
        read_snapshot_from_conn(
            &conn,
            snapshot_seq,
            now_wall_s,
            daemon_connected,
            doctor,
            start,
        )
    }
}

/// Shared snapshot reader usable both by `LedgerReader` (`mode=ro`) and in-memory tests.
pub fn read_snapshot_from_conn(
    conn: &Connection,
    snapshot_seq: u64,
    now_wall_s: i64,
    daemon_connected: bool,
    doctor: DoctorReport,
    start: Instant,
) -> Result<CockpitSnapshot, StoreError> {
    read_snapshot_with_in_memory_telemetry(
        conn,
        snapshot_seq,
        now_wall_s,
        daemon_connected,
        doctor,
        start,
        None,
    )
}

/// Shared snapshot reader with optional in-memory typed telemetry cache (bypasses JSON roundtrips).
pub fn read_snapshot_with_in_memory_telemetry(
    conn: &Connection,
    snapshot_seq: u64,
    now_wall_s: i64,
    daemon_connected: bool,
    doctor: DoctorReport,
    start: Instant,
    in_memory_telemetry: Option<&InMemoryTelemetry>,
) -> Result<CockpitSnapshot, StoreError> {
    let policy = AdmissionPolicy::default();

    let (reconciliation_pending, colab_socket_state_s, colab_socket_detail): (i64, String, String) =
        conn.query_row(
            "SELECT reconciliation_pending, colab_socket_state, colab_socket_detail
            FROM ledger_state WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;

    let has_accounts_table: bool = conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='accounts')",
        )?
        .query_row([], |r| r.get(0))?;

    let mut active_leases = Vec::new();
    let mut combined_rate: i64 = 0;
    {
        let sql = if has_accounts_table {
            "SELECT lease_id, profile_id, owner_id, lane, accelerator, state, rate_max_mcu_h,
                    reserved_mcu, ttl_s, tail_s, created_wall_s, release_confirmed_wall_s, job_label
             FROM leases WHERE state NOT IN ('RELEASED','VOIDED') ORDER BY profile_id ASC, lane ASC, created_wall_s ASC"
        } else {
            "SELECT lease_id, 'per', owner_id, lane, accelerator, state, rate_max_mcu_h,
                    reserved_mcu, ttl_s, tail_s, created_wall_s, release_confirmed_wall_s, job_label
             FROM leases WHERE state NOT IN ('RELEASED','VOIDED') ORDER BY lane ASC, created_wall_s ASC"
        };
        let mut stmt = conn.prepare_cached(sql)?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, i64>(9)?,
                r.get::<_, i64>(10)?,
                r.get::<_, Option<i64>>(11)?,
                r.get::<_, String>(12)?,
            ))
        })?;
        for row in rows {
            let (id, acct_id, owner, lane_s, acc_s, st_s, rate, res, ttl, tail, created, rel, job) =
                row?;
            let lane = LaneKind::parse(&lane_s)
                .ok_or_else(|| StoreError::Domain(format!("invalid lane: {lane_s}")))?;
            let acc = Accelerator::parse(&acc_s)
                .ok_or_else(|| StoreError::Domain(format!("invalid acc: {acc_s}")))?;
            let st = LeaseState::parse(&st_s)
                .ok_or_else(|| StoreError::Domain(format!("invalid state: {st_s}")))?;
            if st.potentially_burning() {
                combined_rate = combined_rate.saturating_add(rate);
            }
            active_leases.push(LeaseView {
                lease_id: id,
                account_id: acct_id,
                owner_id: owner,
                lane,
                accelerator: acc,
                state: st,
                rate_max_mcu_h: MilliCu(rate),
                reserved_mcu: MilliCu(res),
                ttl_s: Seconds(ttl as u64),
                tail_s: Seconds(tail as u64),
                created_wall_s: created,
                release_confirmed_wall_s: rel,
                job_label: job,
            });
        }
    }

    let mut outbox_pending = Vec::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT outbox_id, lease_id, effect_kind, status, attempts, created_wall_s 
             FROM effect_outbox WHERE status IN ('PENDING','DISPATCHED','FAILED') 
             ORDER BY outbox_id DESC LIMIT 32",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(OutboxItemView {
                outbox_id: r.get(0)?,
                lease_id: r.get(1)?,
                effect_kind: r.get(2)?,
                status: r.get(3)?,
                attempts: r.get(4)?,
                created_wall_s: r.get(5)?,
            })
        })?;
        for row in rows {
            outbox_pending.push(row?);
        }
    }

    let mut owners = Vec::new();
    let mut total_fv_used: i64 = 0;
    let mut total_fm_used: i64 = 0;
    {
        let mut stmt = conn.prepare_cached(
            "SELECT owner_id, colab_used_mcu, colab_limit_mcu, gcp_used_uusd, gcp_limit_uusd, 
                    flow_video_used, flow_video_limit, flow_music_used, flow_music_limit 
             FROM owner_budgets ORDER BY colab_limit_mcu DESC, gcp_limit_uusd DESC, owner_id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let id: String = r.get(0)?;
            let reserved = active_leases
                .iter()
                .filter(|l| l.owner_id == id)
                .fold(0_i64, |sum, l| sum.saturating_add(l.reserved_mcu.0));
            let remaining = r
                .get::<_, i64>(2)?
                .saturating_sub(r.get(1)?)
                .saturating_sub(reserved)
                .max(0);
            Ok(OwnerBudgetView {
                colab_reserved_mcu: MilliCu(reserved),
                colab_remaining_mcu: MilliCu(remaining),
                owner_id: r.get(0)?,
                colab_used_mcu: MilliCu(r.get(1)?),
                colab_limit_mcu: MilliCu(r.get(2)?),
                gcp_used_uusd: MicroUsd(r.get(3)?),
                gcp_limit_uusd: MicroUsd(r.get(4)?),
                flow_video_used: FlowCredits(r.get(5)?),
                flow_video_limit: FlowCredits(r.get(6)?),
                flow_music_used: FlowCredits(r.get(7)?),
                flow_music_limit: FlowCredits(r.get(8)?),
            })
        })?;
        for row in rows {
            let o = row?;
            total_fv_used += o.flow_video_used.0;
            total_fm_used += o.flow_music_used.0;
            owners.push(o);
        }
    }

    // Per-account local GCP spend totals.
    let mut local_gcp_by_profile: HashMap<String, (i64, i64, i64)> = HashMap::new();
    {
        let sql = if has_accounts_table {
            "SELECT
                profile_id,
                COALESCE(SUM(CASE WHEN state='SETTLED' THEN settled_uusd ELSE reserved_uusd END), 0),
                COALESCE(SUM(CASE WHEN state='RESERVED' THEN reserved_uusd ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN created_wall_s >= ?1 THEN (CASE WHEN state='SETTLED' THEN settled_uusd ELSE reserved_uusd END) ELSE 0 END), 0)
             FROM gcp_spend_ledger WHERE state <> 'CANCELLED'
             GROUP BY profile_id"
        } else {
            "SELECT
                'per',
                COALESCE(SUM(CASE WHEN state='SETTLED' THEN settled_uusd ELSE reserved_uusd END), 0),
                COALESCE(SUM(CASE WHEN state='RESERVED' THEN reserved_uusd ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN created_wall_s >= ?1 THEN (CASE WHEN state='SETTLED' THEN settled_uusd ELSE reserved_uusd END) ELSE 0 END), 0)
             FROM gcp_spend_ledger WHERE state <> 'CANCELLED'"
        };
        let mut stmt = conn.prepare_cached(sql)?;
        let rows = stmt.query_map([now_wall_s.saturating_sub(3_600)], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            let (pid, spent, reserved, hourly) = row?;
            local_gcp_by_profile.insert(pid, (spent, reserved, hourly));
        }
    }

    let mut agy_quota: Option<AgyQuotaView> = None;
    let mut gcp_billing: Option<GcpBillingView> = None;
    let mut local_services: Vec<LiveServiceProbeView> = Vec::new();
    let mut colab_api: Option<ColabApiStatusView> = None;
    if let Some(mem) = in_memory_telemetry {
        agy_quota = mem.agy_quota.clone();
        gcp_billing = mem.gcp_billing.clone();
        local_services = mem.local_services.clone();
        colab_api = mem.colab_api.clone();
    } else {
        let has_telemetry_cache: bool = conn
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='live_telemetry_cache')",
            )?
            .query_row([], |r| r.get(0))?;
        if has_telemetry_cache {
            let mut stmt =
                conn.prepare_cached("SELECT source_key, payload_json FROM live_telemetry_cache")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (key, payload) = row?;
                match key.as_str() {
                    "agy_quota" => {
                        if let Ok(parsed) = serde_json::from_str::<AgyQuotaView>(&payload) {
                            agy_quota = Some(parsed);
                        }
                    }
                    "gcp_billing" => {
                        if let Ok(parsed) = serde_json::from_str::<GcpBillingView>(&payload) {
                            gcp_billing = Some(parsed);
                        }
                    }
                    "local_services" => {
                        if let Ok(parsed) =
                            serde_json::from_str::<Vec<LiveServiceProbeView>>(&payload)
                        {
                            local_services = parsed;
                        }
                    }
                    "colab_api" => {
                        if let Ok(parsed) = serde_json::from_str::<ColabApiStatusView>(&payload) {
                            colab_api = Some(parsed);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Read multi-account registry, per-account telemetry, Agy cache, and per-account gates.
    let mut profiles: Vec<AccountProfileView> = Vec::new();
    let mut account_recon_map: HashMap<String, bool> = HashMap::new();
    let mut account_agy_map: HashMap<String, AccountAgyStatusView> = HashMap::new();
    let mut account_gcp_map: HashMap<String, GcpBillingView> = HashMap::new();
    let mut account_api_map: HashMap<String, ColabApiStatusView> = HashMap::new();
    let mut account_gates_passed: HashMap<(String, String), bool> = HashMap::new();

    if has_accounts_table {
        {
            let mut stmt = conn.prepare_cached(
                "SELECT profile_id, alias, short_code, display_order, enabled, colab_auth,
                        keychain_service, keychain_account, gcp_project_id, bq_billing_table,
                        gcloud_config, adc_credentials_path, verified_subject_id
                 FROM accounts
                 ORDER BY display_order ASC, profile_id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(AccountProfileView {
                    profile_id: r.get(0)?,
                    alias: r.get(1)?,
                    short_code: r.get(2)?,
                    display_order: r.get::<_, i64>(3)? as u32,
                    enabled: r.get::<_, i64>(4)? != 0,
                    colab_auth: parse_auth_key(&r.get::<_, String>(5)?),
                    keychain_service: r.get(6)?,
                    keychain_account: r.get(7)?,
                    gcp_project_id: r.get(8)?,
                    bq_billing_table: r.get(9)?,
                    gcloud_config: r.get(10)?,
                    adc_credentials_path: r.get(11)?,
                    verified_subject_id: r.get(12)?,
                })
            })?;
            for row in rows {
                profiles.push(row?);
            }
        }
        {
            let mut stmt = conn.prepare_cached(
                "SELECT profile_id, reconciliation_pending FROM account_ledger_state",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0))
            })?;
            for row in rows {
                let (pid, recon) = row?;
                account_recon_map.insert(pid, recon);
            }
        }
        {
            let mut stmt = conn.prepare_cached(
                "SELECT profile_id, is_active_cli_account, observed_wall_s, payload_json
                 FROM account_agy_cache",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)? != 0,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for row in rows {
                let (pid, active, obs, payload) = row?;
                let parsed = if payload.is_empty() {
                    None
                } else {
                    serde_json::from_str::<AgyQuotaView>(&payload).ok()
                };
                let effective_obs = parsed.as_ref().and_then(|q| q.observed_wall_s).or(
                    if obs > 0 { Some(obs) } else { None },
                );
                account_agy_map.insert(
                    pid,
                    AccountAgyStatusView {
                        is_active_cli_account: active,
                        observed_wall_s: effective_obs,
                        quota: parsed,
                    },
                );
            }
        }
        {
            let mut stmt = conn.prepare_cached(
                "SELECT profile_id, source_key, payload_json FROM account_telemetry_cache",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (pid, key, payload) = row?;
                match key.as_str() {
                    "gcp_billing" => {
                        if let Ok(parsed) = serde_json::from_str::<GcpBillingView>(&payload) {
                            account_gcp_map.insert(pid, parsed);
                        }
                    }
                    "colab_api" => {
                        if let Ok(parsed) = serde_json::from_str::<ColabApiStatusView>(&payload) {
                            account_api_map.insert(pid, parsed);
                        }
                    }
                    _ => {}
                }
            }
        }
        {
            let mut stmt = conn.prepare_cached(
                "SELECT g.profile_id, g.gate_id, g.status
                 FROM account_gate_audit_seq g
                 INNER JOIN (
                     SELECT profile_id, gate_id, MAX(seq) AS max_seq
                     FROM account_gate_audit_seq
                     GROUP BY profile_id, gate_id
                 ) m ON g.profile_id = m.profile_id AND g.gate_id = m.gate_id AND g.seq = m.max_seq",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (pid, gid, st) = row?;
                account_gates_passed.insert((pid, gid), st == "PASS");
            }
        }
    }

    if let Some(mem) = in_memory_telemetry {
        for (pid, billing) in &mem.account_gcp_billing {
            account_gcp_map.insert(pid.clone(), billing.clone());
        }
        for (pid, api_view) in &mem.account_colab_api {
            account_api_map.insert(pid.clone(), api_view.clone());
        }
        for (pid, agy_status) in &mem.account_agy_cache {
            account_agy_map.insert(pid.clone(), agy_status.clone());
        }
        if let Some(ref active_pid) = mem.active_agy_profile_id {
            for (pid, st) in &mut account_agy_map {
                st.is_active_cli_account = pid == active_pid;
            }
            if let Some(ref live_q) = agy_quota {
                account_agy_map.insert(
                    active_pid.clone(),
                    AccountAgyStatusView {
                        is_active_cli_account: true,
                        observed_wall_s: live_q.observed_wall_s,
                        quota: Some(live_q.clone()),
                    },
                );
            }
        }
    }

    // Ensure the active agy account reflects live agy_quota if present in memory/cache.
    if let Some(ref live_q) = agy_quota {
        let active_pid = account_agy_map
            .iter()
            .find(|(_, v)| v.is_active_cli_account)
            .map(|(k, _)| k.clone())
            .unwrap_or_else(|| DEFAULT_PROFILE_ID.to_string());
        let entry = account_agy_map
            .entry(active_pid)
            .or_insert(AccountAgyStatusView {
                is_active_cli_account: true,
                observed_wall_s: live_q.observed_wall_s,
                quota: None,
            });
        if entry.quota.is_none()
            || live_q.observed_wall_s.unwrap_or(0) >= entry.observed_wall_s.unwrap_or(0)
        {
            entry.is_active_cli_account = true;
            entry.observed_wall_s = live_q.observed_wall_s;
            entry.quota = Some(live_q.clone());
        }
    }

    // Build per-account snapshots + duplicate-subject guard + fleet rollups.
    let mut accounts: Vec<AccountSnapshotView> = Vec::with_capacity(profiles.len());
    let mut seen_subjects: HashMap<String, String> = HashMap::new();
    let mut primary_api: Option<ColabApiStatusView> = None;
    let mut primary_ledger_age_s: u64 = 0;
    let mut fleet_colab_recorded = false;
    let mut fleet_colab_available_mcu: i64 = 0;
    let mut fleet_gcp_spent_uusd: i64 = 0;
    let mut fleet_gcp_hourly_uusd: i64 = 0;
    let mut distinct_enabled_count: i64 = 0;

    for profile in profiles {
        let pid = profile.profile_id.clone();
        let acct_recon =
            account_recon_map.get(&pid).copied().unwrap_or(false)
                || (pid == DEFAULT_PROFILE_ID && reconciliation_pending != 0);
        let acct_leases_count = active_leases
            .iter()
            .filter(|l| l.account_id == pid)
            .count() as u32;
        let acct_rate: i64 = active_leases
            .iter()
            .filter(|l| l.account_id == pid && l.state.potentially_burning())
            .fold(0_i64, |sum, l| sum.saturating_add(l.rate_max_mcu_h.0));

        let acct_unresolved = acct_recon || !outbox_pending.is_empty() || !daemon_connected;
        let mut acct_monitor = crate::monitor::read_monitor_for_profile(
            conn,
            &pid,
            now_wall_s,
            policy.max_balance_age_s.0,
            &active_leases,
            acct_unresolved,
        )?;
        let acct_verified = in_memory_telemetry.is_none_or(|mem| {
            mem.account_colab_verified
                .get(&pid)
                .copied()
                .unwrap_or(pid == DEFAULT_PROFILE_ID && mem.colab_verified)
        });
        if !daemon_connected || !acct_verified {
            acct_monitor.stale = true;
            acct_monitor.estimated_minutes = None;
            acct_monitor.check = None;
        }
        let acct_storage_err = in_memory_telemetry.is_some_and(|mem| {
            mem.account_colab_storage_error
                .get(&pid)
                .copied()
                .unwrap_or(pid == DEFAULT_PROFILE_ID && mem.colab_storage_error)
        });
        acct_monitor.storage_error = acct_storage_err;
        if acct_monitor.storage_error {
            acct_monitor.history.clear();
            acct_monitor.history_account_id = None;
        }

        let current_reading = acct_monitor
            .check
            .as_ref()
            .and_then(|c| c.reading.as_ref())
            .filter(|_| !acct_monitor.stale);
        let acct_balance_recorded = current_reading.is_some();
        let acct_available_mcu = current_reading.map_or(0, |r| r.balance_mcu.0);

        // Duplicate Google subject guard: never double-count CU if two profiles signed into the same account!
        let active_subject = acct_monitor
            .check
            .as_ref()
            .and_then(|c| c.account_id.as_ref())
            .or(profile.verified_subject_id.as_ref())
            .cloned();
        let duplicate_of_profile_id = if profile.enabled {
            if let Some(ref subj) = active_subject {
                if let Some(first_pid) = seen_subjects.get(subj) {
                    Some(first_pid.clone())
                } else {
                    seen_subjects.insert(subj.clone(), pid.clone());
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        let (local_spent, local_reserved, local_hourly) = local_gcp_by_profile
            .get(&pid)
            .copied()
            .unwrap_or((0, 0, 0));
        let acct_gcp_billing = account_gcp_map.get(&pid).cloned().or_else(|| {
            if pid == DEFAULT_PROFILE_ID {
                gcp_billing.clone()
            } else {
                None
            }
        });
        let acct_gcp_spent = match acct_gcp_billing.as_ref().filter(|b| b.error.is_none()) {
            Some(b) => b
                .gross_uusd
                .0
                .saturating_add(local_reserved)
                .max(local_spent),
            None => local_spent,
        };
        let acct_gcp_hourly = match acct_gcp_billing.as_ref().filter(|b| b.error.is_none()) {
            Some(b) => b.hourly_gross_uusd.0.max(local_hourly),
            None => local_hourly,
        };

        let mut acct_api = account_api_map
            .get(&pid)
            .cloned()
            .or_else(|| {
                if pid == DEFAULT_PROFILE_ID {
                    colab_api.clone()
                } else {
                    None
                }
            })
            .unwrap_or_default();
        if acct_api.project_id.is_empty()
            && let Some(ref proj) = profile.gcp_project_id
        {
            acct_api.project_id = proj.clone();
        }
        acct_api.live_rate_mcu_h = current_reading.map(|r| r.rate_mcu_h);
        acct_api.active_assignments = current_reading.map(|r| r.active_assignments);
        acct_api.monitor = Some(Box::new(acct_monitor.clone()));

        let acct_agy = account_agy_map
            .get(&pid)
            .cloned()
            .or(Some(AccountAgyStatusView {
                is_active_cli_account: false,
                observed_wall_s: None,
                quota: None,
            }));

        let g1_passed = account_gates_passed
            .get(&(pid.clone(), "G1".to_string()))
            .copied()
            .unwrap_or(false);
        let g11_passed = account_gates_passed
            .get(&(pid.clone(), "G11".to_string()))
            .copied()
            .unwrap_or(false);

        if pid == DEFAULT_PROFILE_ID || primary_api.is_none() {
            primary_api = Some(acct_api.clone());
            primary_ledger_age_s = acct_monitor.history.first().map_or(0, |r| {
                now_wall_s.saturating_sub(r.observed_wall_s).max(0) as u64
            });
        }

        if profile.enabled && duplicate_of_profile_id.is_none() {
            distinct_enabled_count += 1;
            if acct_balance_recorded {
                fleet_colab_recorded = true;
                fleet_colab_available_mcu =
                    fleet_colab_available_mcu.saturating_add(acct_available_mcu);
            }
            fleet_gcp_spent_uusd = fleet_gcp_spent_uusd.saturating_add(acct_gcp_spent);
            fleet_gcp_hourly_uusd = fleet_gcp_hourly_uusd.saturating_add(acct_gcp_hourly);
        }

        accounts.push(AccountSnapshotView {
            profile,
            duplicate_of_profile_id,
            colab_balance_recorded: acct_balance_recorded,
            colab_available_mcu: MilliCu(acct_available_mcu),
            colab_floor_mcu: MilliCu::SOFT_FLOOR,
            combined_rate_mcu_h: MilliCu(acct_rate),
            max_combined_rate_mcu_h: policy.max_combined_rate_mcu_h,
            active_lease_count: acct_leases_count,
            reconciliation_pending: acct_recon,
            gcp_spent_uusd: MicroUsd(acct_gcp_spent),
            gcp_active_cap_uusd: policy.gcp_active_ceiling_uusd,
            gcp_hourly_uusd: MicroUsd(acct_gcp_hourly),
            flow_video_cap: FlowCredits(9_500),
            flow_music_cap: FlowCredits(29_000),
            g1_passed,
            g11_passed,
            monitor: Some(Box::new(acct_monitor)),
            gcp_billing: acct_gcp_billing,
            colab_api: Some(acct_api),
            agy: acct_agy,
        });
    }

    let fleet_scale = distinct_enabled_count.max(1);
    // Schema v6 triggers enforce one rate cap over all accounts (Decision D6, Option 6A). A
    // ledger from before v6 still has one cap for each account.
    let global_rate_cap: bool = conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('ledger_state') WHERE name='cap_scope')",
        )?
        .query_row([], |r| r.get(0))?;
    let rate_cap_scale = if global_rate_cap { 1 } else { fleet_scale };
    let coding_window_label = match agy_quota.as_ref() {
        Some(q) if q.ok => q.summary_label.clone(),
        Some(_) => "agy usage error (check System)".to_string(),
        None => "Not yet polled (run ultra sync)".to_string(),
    };

    // Build full G1..G12 table with latest audited seq per gate.
    let mut latest_by_gate: HashMap<String, (i64, GateStatus, String, String, i64)> =
        HashMap::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT g.gate_id, g.seq, g.status, g.evidence_summary, g.detail, g.verified_wall_s 
             FROM gate_audit_seq g 
             INNER JOIN (SELECT gate_id, MAX(seq) AS max_seq FROM gate_audit_seq GROUP BY gate_id) m 
             ON g.gate_id = m.gate_id AND g.seq = m.max_seq",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        for row in rows {
            let (gid, seq, st_s, sum, det, ts) = row?;
            let st = GateStatus::parse(&st_s).unwrap_or(GateStatus::Pending);
            latest_by_gate.insert(gid, (seq, st, sum, det, ts));
        }
    }

    let gate_defaults: [(&str, &str); 12] = [
        ("G1", "Colab unassign() teardown latency"),
        ("G2", "PID-1 SIGTERM after SIGSTOP"),
        ("G3", "Unattended runtime idle cutoff"),
        ("G4", "/proc/net/tcp{,6} socket baseline"),
        ("G5", "GCS V4 PUT generation & length lock"),
        ("G6", "IAM signBlob 6h5m credential TTL"),
        ("G7", "v1beta/auth_tokens 15m single-use"),
        ("G8", "Colab & Notebook MCP schemas"),
        ("G9", "Container zstd binary availability"),
        ("G10", "uv Python 3.12.3 sqlite-vec vec0"),
        ("G11", "Empirical 10m CU burn & FIFO order"),
        ("G12", "Unmodified agy 1.5.20 statusLine JSON"),
    ];
    let mut gates = Vec::with_capacity(12);
    let mut first_non_pass_gate: Option<String> = None;
    for (gid, default_desc) in gate_defaults {
        if let Some((seq, st, sum, det, ts)) = latest_by_gate.get(gid) {
            if *st != GateStatus::Pass && first_non_pass_gate.is_none() {
                first_non_pass_gate = Some(format!("{gid} {}", st.as_str()));
            }
            gates.push(GateRecordView {
                gate_id: gid.to_string(),
                gate_seq: *seq,
                status: *st,
                evidence_summary: sum.clone(),
                detail: det.clone(),
                verified_wall_s: Some(*ts),
                age_label: format_age(now_wall_s.saturating_sub(*ts)),
            });
        } else {
            if first_non_pass_gate.is_none() {
                first_non_pass_gate = Some(format!("{gid} PENDING"));
            }
            gates.push(GateRecordView {
                gate_id: gid.to_string(),
                gate_seq: 0,
                status: GateStatus::Pending,
                evidence_summary: default_desc.to_string(),
                detail: format!("{gid} has not yet logged a live gate_audit_seq record."),
                verified_wall_s: None,
                age_label: "-".to_string(),
            });
        }
    }

    let mut bench_receipts = Vec::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT receipt_id, model_rev, experiment, kl_divergence, ppl_delta_pct, 
                    delta_nll, tier4_passed, tier4_total, verdict, created_wall_s 
             FROM bench_receipts ORDER BY created_wall_s DESC LIMIT 32",
        )?;
        let rows = stmt.query_map([], |r| {
            let v_s: String = r.get(8)?;
            Ok(BenchReceiptView {
                receipt_id: r.get(0)?,
                model_rev: r.get(1)?,
                experiment: r.get(2)?,
                kl_divergence: r.get(3)?,
                ppl_delta_pct: r.get(4)?,
                delta_nll: r.get(5)?,
                tier4_passed: r.get::<_, i64>(6)? as u32,
                tier4_total: r.get::<_, i64>(7)? as u32,
                verdict: if v_s == "PASS" {
                    BenchVerdict::Pass
                } else {
                    BenchVerdict::Fail
                },
                created_wall_s: r.get(9)?,
            })
        })?;
        for row in rows {
            bench_receipts.push(row?);
        }
    }

    let mut recent_events = Vec::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT event_id, wall_s, severity, summary FROM audit_events ORDER BY event_id DESC LIMIT 20",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(AuditEventView {
                event_id: r.get(0)?,
                wall_s: r.get(1)?,
                severity: r.get(2)?,
                summary: r.get(3)?,
            })
        })?;
        for row in rows {
            recent_events.push(row?);
        }
    }

    let colab_socket_evidence = match colab_socket_state_s.as_str() {
        "PASS" => SocketEvidenceState::Pass,
        "STALE" => SocketEvidenceState::Stale,
        "VIOLATION" => SocketEvidenceState::Violation,
        _ => SocketEvidenceState::Unknown,
    };

    let any_pending_mcu = accounts.iter().any(|a| {
        a.monitor
            .as_ref()
            .is_some_and(|m| m.pending_mcu.0 > 0)
    });
    let any_account_recon =
        reconciliation_pending != 0 || accounts.iter().any(|a| a.reconciliation_pending);
    let settling = active_leases
        .iter()
        .any(|l| matches!(l.state, LeaseState::Settling | LeaseState::ReleaseConfirmed))
        || any_pending_mcu;
    let unresolved = any_account_recon
        || active_leases
            .iter()
            .any(|l| matches!(l.state, LeaseState::Unknown | LeaseState::StopRequested));
    let settlement = SettlementStatusView {
        label: if unresolved {
            "Release unverified"
        } else if settling {
            "Settlement unverified"
        } else {
            "No pending local settlement"
        }
        .into(),
        cooldown_remaining_s: None,
        awaiting_balance_refresh: settling,
    };

    let admission_state = AdmissionBannerState::Blocked;
    let mut admission_reason = String::from("Monitoring only. Runtime control is disabled.");
    if unresolved || settling {
        admission_reason.push_str(&format!(" {}.", settlement.label));
    }
    if let Some(gate) = first_non_pass_gate {
        admission_reason.push_str(&format!(" {gate}."));
    }

    let mac_binding_status = if doctor.mac_loopback_ok {
        "Loopback only".to_string()
    } else {
        "Wildcard bind found".to_string()
    };

    // Jules Dec 31 2026 shutdown deadline (visible only while before 2027-01-01 UTC = 1798761600)
    let jules_deadline_note = if now_wall_s < 1_798_761_600 {
        Some("Archive Jules before 2026-12-31".to_string())
    } else {
        None
    };

    let elapsed_tenths = (start.elapsed().as_micros() / 100).min(u32::MAX as u128) as u32;

    Ok(CockpitSnapshot {
        protocol_version: PROTOCOL_VERSION,
        snapshot_seq,
        captured_wall_s: now_wall_s,
        ledger_age_s: primary_ledger_age_s,
        daemon_connected,
        reconciliation_pending: any_account_recon,
        admission_state,
        admission_reason,
        mac_binding_status,
        colab_socket_evidence,
        colab_socket_detail,
        active_leases,
        combined_rate_mcu_h: MilliCu(combined_rate),
        max_combined_rate_mcu_h: MilliCu(
            policy
                .max_combined_rate_mcu_h
                .0
                .saturating_mul(rate_cap_scale),
        ),
        outbox_pending,
        settlement,
        allowances: AllowanceSummaryView {
            colab_balance_recorded: fleet_colab_recorded,
            colab_available_mcu: MilliCu(fleet_colab_available_mcu),
            colab_active_cap_mcu: MilliCu::ZERO,
            colab_floor_mcu: MilliCu::SOFT_FLOOR,
            colab_day83_unlocked: false,
            oldest_tranche_age_days: 0,
            gcp_spent_uusd: MicroUsd(fleet_gcp_spent_uusd),
            gcp_active_cap_uusd: MicroUsd(
                policy
                    .gcp_active_ceiling_uusd
                    .0
                    .saturating_mul(fleet_scale),
            ),
            gcp_hourly_uusd: MicroUsd(fleet_gcp_hourly_uusd),
            gcp_hourly_stop_uusd: policy.gcp_hourly_stop_uusd,
            flow_video_used: FlowCredits(total_fv_used),
            flow_video_cap: FlowCredits(9_500_i64.saturating_mul(fleet_scale)),
            flow_music_used: FlowCredits(total_fm_used),
            flow_music_cap: FlowCredits(29_000_i64.saturating_mul(fleet_scale)),
            coding_window_label,
            jules_deadline_note,
        },
        owners,
        gates,
        bench_receipts,
        doctor,
        recent_events,
        search_results: vec![],
        search_query: String::new(),
        diagnostics_latency_ms_tenths: elapsed_tenths,
        agy_quota,
        gcp_billing,
        local_services,
        colab_api: primary_api.or(colab_api),
        accounts,
    })
}

/// Query an optional read-only `rag.db` (`SQLITE_OPEN_READ_ONLY` + `query_only=ON`).
/// Returns empty `Vec` if `rag.db` is absent or lacks expected FTS/chunk tables.
pub fn search_rag_db(rag_db_path: &Path, query: &str, limit: usize) -> Vec<SearchHitView> {
    let trimmed = query.trim();
    if trimmed.is_empty() || limit == 0 || !rag_db_path.is_file() {
        return Vec::new();
    }
    let Ok(conn) = Connection::open_with_flags(
        rag_db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Vec::new();
    };
    let _ = conn.busy_timeout(std::time::Duration::from_millis(50));
    if conn.pragma_update(None, "query_only", "ON").is_err() {
        return Vec::new();
    }
    let has_fts: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='chunks_fts')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);
    if !has_fts {
        return Vec::new();
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT CAST(rowid AS TEXT), COALESCE(source_repo, 'rag'), COALESCE(title, ''), COALESCE(snippet, ''), -bm25(chunks_fts)
         FROM chunks_fts
         WHERE chunks_fts MATCH ?1
         ORDER BY bm25(chunks_fts) ASC
         LIMIT ?2",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(rusqlite::params![trimmed, limit as i64], |r| {
        Ok(SearchHitView {
            hit_id: r.get(0)?,
            source_repo: r.get(1)?,
            title: r.get(2)?,
            snippet: r.get(3)?,
            rrf_score: r.get(4)?,
            tier: DataTier::T1Workspace,
            provenance: Provenance::NONE,
        })
    }) else {
        return Vec::new();
    };
    rows.filter_map(Result::ok).collect()
}

fn format_age(delta_s: i64) -> String {
    let s = delta_s.max(0) as u64;
    if s < 60 {
        format!("{s}s")
    } else if s < 3_600 {
        format!("{}m", s / 60)
    } else if s < 86_400 {
        format!("{}h", s / 3_600)
    } else {
        format!("{}d", s / 86_400)
    }
}
