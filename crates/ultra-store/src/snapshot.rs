use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use ultra_contract::{
    AccountAgyStatusView, AccountProfileView, AccountSnapshotView, AdmissionBannerState,
    AgyQuotaView, AllowanceSummaryView, ApprovalKind, ApprovalSummaryView, AuditEventView,
    BenchReceiptView, CockpitSnapshot, ColabApiStatusView, DEFAULT_PROFILE_ID, DoctorReport,
    GateRecordView, GateStatus, GcpBillingView, HardwareCatalogItemView, LeaseView,
    LiveServiceProbeView, OutboxItemView, OwnerBudgetView, OwnerMonthlyUsageView, PROTOCOL_VERSION,
    RuntimeLeaseV4View, SearchHitView, SettlementRecordView, SettlementStatusView,
    SocketEvidenceState, StopStage, StopStageEventView, StopTimelineView,
};
use ultra_domain::{
    Accelerator, AdmissionPolicy, BenchVerdict, DataTier, FlowCredits, LaneKind, LeaseState,
    MicroUsd, MilliCu, Provenance, Seconds,
};

use crate::StoreError;
use crate::monitor::parse_auth_key;
use crate::runtime_control::{
    GATE_POLICY_REV, RuntimeLeaseRecord, STOP_ALERT_FAILURES, budget_period_utc,
    read_runtime_leases, stop_effects_in,
};

/// Blindness age that shows in the alert.
const BLIND_ALERT_S: i64 = 60;
/// Most stop timelines and settlement records in one snapshot.
const STOP_TIMELINE_LIMIT: i64 = 16;
const SETTLEMENT_LIMIT: i64 = 32;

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
    pub account_agy_synced: bool,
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
    let has_v6_account_gates: bool = has_accounts_table
        && conn
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('account_gate_audit_seq') WHERE name='source')",
            )?
            .query_row([], |r| r.get(0))?;

    // Every non-terminal lease, for the totals. `unnamed` are those with hardware that v3 cannot
    // name: they count everywhere and appear only in `runtime_leases`.
    let mut ledger_leases = Vec::new();
    let mut unnamed: HashSet<String> = HashSet::new();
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
            // The placeholder never leaves this function: `unnamed` leases are filtered out.
            let acc = Accelerator::parse(&acc_s).unwrap_or_else(|| {
                unnamed.insert(id.clone());
                Accelerator::L4Ada
            });
            let st = LeaseState::parse(&st_s)
                .ok_or_else(|| StoreError::Domain(format!("invalid state: {st_s}")))?;
            if st.potentially_burning() {
                combined_rate = combined_rate.saturating_add(rate);
            }
            ledger_leases.push(LeaseView {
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

    let month_start = crate::gce::utc_month_start_wall_s(now_wall_s);
    let next_month_start = crate::gce::utc_next_month_start_wall_s(now_wall_s);
    let mut owner_monthly_gcp_used: HashMap<String, i64> = HashMap::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT owner_id, COALESCE(SUM(settled_uusd), 0)
               FROM gcp_spend_ledger
              WHERE state = 'SETTLED'
                AND COALESCE(settled_wall_s, created_wall_s) >= ?1
                AND COALESCE(settled_wall_s, created_wall_s) < ?2
              GROUP BY owner_id",
        )?;
        let rows = stmt.query_map([month_start, next_month_start], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (owner, used) = row?;
            owner_monthly_gcp_used.insert(owner, used);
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
            let reserved = ledger_leases
                .iter()
                .filter(|l| l.owner_id == id)
                .fold(0_i64, |sum, l| sum.saturating_add(l.reserved_mcu.0));
            let remaining = r
                .get::<_, i64>(2)?
                .saturating_sub(r.get(1)?)
                .saturating_sub(reserved)
                .max(0);
            let gcp_used = owner_monthly_gcp_used.get(&id).copied().unwrap_or(0);
            Ok(OwnerBudgetView {
                colab_reserved_mcu: MilliCu(reserved),
                colab_remaining_mcu: MilliCu(remaining),
                owner_id: id,
                colab_used_mcu: MilliCu(r.get(1)?),
                colab_limit_mcu: MilliCu(r.get(2)?),
                gcp_used_uusd: MicroUsd(gcp_used),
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

    // Per-account local GCP spend totals using the same UTC monthly & trailing-hour windows as GCE admission.
    let mut local_gcp_by_profile: HashMap<String, (i64, i64, i64)> = HashMap::new();
    {
        let hour_start = now_wall_s.saturating_sub(3_600);
        let sql = if has_accounts_table {
            "SELECT
                profile_id,
                COALESCE(SUM(CASE
                    WHEN state='RESERVED' THEN reserved_uusd
                    WHEN state='SETTLED' AND COALESCE(settled_wall_s, created_wall_s) >= ?2
                         AND COALESCE(settled_wall_s, created_wall_s) < ?3 THEN settled_uusd
                    ELSE 0
                END), 0),
                COALESCE(SUM(CASE WHEN state='RESERVED' THEN reserved_uusd ELSE 0 END), 0),
                COALESCE(SUM(CASE
                    WHEN state='RESERVED' THEN reserved_uusd
                    WHEN state='SETTLED' AND COALESCE(settled_wall_s, created_wall_s) >= ?1 THEN settled_uusd
                    ELSE 0
                END), 0)
             FROM gcp_spend_ledger WHERE state <> 'CANCELLED'
             GROUP BY profile_id"
        } else {
            "SELECT
                'per',
                COALESCE(SUM(CASE
                    WHEN state='RESERVED' THEN reserved_uusd
                    WHEN state='SETTLED' AND COALESCE(settled_wall_s, created_wall_s) >= ?2
                         AND COALESCE(settled_wall_s, created_wall_s) < ?3 THEN settled_uusd
                    ELSE 0
                END), 0),
                COALESCE(SUM(CASE WHEN state='RESERVED' THEN reserved_uusd ELSE 0 END), 0),
                COALESCE(SUM(CASE
                    WHEN state='RESERVED' THEN reserved_uusd
                    WHEN state='SETTLED' AND COALESCE(settled_wall_s, created_wall_s) >= ?1 THEN settled_uusd
                    ELSE 0
                END), 0)
             FROM gcp_spend_ledger WHERE state <> 'CANCELLED'"
        };
        let mut stmt = conn.prepare_cached(sql)?;
        let rows = stmt.query_map([hour_start, month_start, next_month_start], |r| {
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
                let effective_obs = parsed
                    .as_ref()
                    .and_then(|q| q.observed_wall_s)
                    .or(if obs > 0 { Some(obs) } else { None });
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
        if has_v6_account_gates {
            // The newest result of each hardware, and for G4 of each image: a pass of one does
            // not hide a failure, a pending result or an expired pass of another.
            let mut stmt = conn.prepare_cached(
                "SELECT g.profile_id, g.gate_id, g.status, g.expires_wall_s
                 FROM account_gate_audit_seq g
                 INNER JOIN (
                     SELECT MAX(ag.seq) AS max_seq
                     FROM account_gate_audit_seq ag
                     INNER JOIN accounts aa ON aa.profile_id = ag.profile_id
                     WHERE ag.source IN ('DAEMON_INTERNAL', 'CALIBRATION_EXECUTOR')
                       AND ag.policy_rev = ?1
                       AND ag.verified_subject_id != ''
                       AND COALESCE(ag.evidence_hash, '') != ''
                       AND ag.verified_subject_id = aa.verified_subject_id
                     GROUP BY ag.profile_id, ag.gate_id, ag.hardware_key,
                         CASE ag.gate_id WHEN 'G4' THEN COALESCE(ag.image_version, '') END
                 ) m ON g.seq = m.max_seq",
            )?;
            let rows = stmt.query_map(params![i64::from(GATE_POLICY_REV)], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            })?;
            // A gate passes only if the newest result of each hardware is a current pass.
            for row in rows {
                let (pid, gid, st, exp) = row?;
                let current_pass = st == "PASS" && exp.is_none_or(|e| e > now_wall_s);
                *account_gates_passed.entry((pid, gid)).or_insert(true) &= current_pass;
            }
        } else {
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
        if mem.account_agy_synced {
            account_agy_map = mem.account_agy_cache.clone();
        } else {
            for (pid, agy_status) in &mem.account_agy_cache {
                account_agy_map.insert(pid.clone(), agy_status.clone());
            }
            if let Some(ref active_pid) = mem.active_agy_profile_id {
                for (pid, st) in &mut account_agy_map {
                    st.is_active_cli_account = pid == active_pid;
                }
            }
        }
    }

    // Never fall back to DEFAULT_PROFILE_ID when no profile is verified active in `account_agy_cache`:
    // an unattributed or other-account agy CLI session must not contaminate Personal (per).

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
        let acct_recon = account_recon_map.get(&pid).copied().unwrap_or(false)
            || (pid == DEFAULT_PROFILE_ID && reconciliation_pending != 0);
        let acct_leases_count = ledger_leases.iter().filter(|l| l.account_id == pid).count() as u32;
        let acct_rate: i64 = ledger_leases
            .iter()
            .filter(|l| l.account_id == pid && l.state.potentially_burning())
            .fold(0_i64, |sum, l| sum.saturating_add(l.rate_max_mcu_h.0));

        let acct_unresolved = acct_recon || !outbox_pending.is_empty() || !daemon_connected;
        let mut acct_monitor = crate::monitor::read_monitor_for_profile(
            conn,
            &pid,
            now_wall_s,
            policy.max_balance_age_s.0,
            &ledger_leases,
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

        let (local_spent, local_reserved, local_hourly) =
            local_gcp_by_profile.get(&pid).copied().unwrap_or((0, 0, 0));
        let acct_gcp_billing = account_gcp_map.get(&pid).cloned().or_else(|| {
            if pid == DEFAULT_PROFILE_ID {
                gcp_billing.clone()
            } else {
                None
            }
        });
        let current_invoice_month = crate::gce::utc_invoice_month(now_wall_s);
        let acct_gcp_spent = match acct_gcp_billing
            .as_ref()
            .filter(|b| b.error.is_none() && b.invoice_month == current_invoice_month)
        {
            Some(b) => b
                .gross_uusd
                .0
                .saturating_add(local_reserved)
                .max(local_spent),
            None => local_spent,
        };
        let acct_gcp_hourly = match acct_gcp_billing
            .as_ref()
            .filter(|b| b.error.is_none() && b.invoice_month == current_invoice_month)
        {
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
    if has_accounts_table {
        if has_v6_account_gates {
            // The newest result of each account and hardware (and for G4 of each image), then the
            // worst of those for each gate. A newer pass of one does not hide a failure of another.
            let mut stmt = conn.prepare_cached(
                "SELECT g.gate_id, g.seq, g.status, g.evidence_summary, g.detail, g.verified_wall_s, g.expires_wall_s
                 FROM account_gate_audit_seq g
                 INNER JOIN accounts a ON a.profile_id = g.profile_id
                 INNER JOIN (
                     SELECT MAX(ag.seq) AS max_seq
                     FROM account_gate_audit_seq ag
                     INNER JOIN accounts aa ON aa.profile_id = ag.profile_id
                     WHERE ag.source IN ('DAEMON_INTERNAL', 'CALIBRATION_EXECUTOR')
                       AND ag.policy_rev = ?1
                       AND ag.verified_subject_id IS NOT NULL
                       AND ag.verified_subject_id != ''
                       AND COALESCE(ag.evidence_hash, '') != ''
                       AND ag.verified_subject_id = aa.verified_subject_id
                     GROUP BY ag.profile_id, ag.gate_id, ag.hardware_key,
                         CASE ag.gate_id WHEN 'G4' THEN COALESCE(ag.image_version, '') END
                 ) m ON g.seq = m.max_seq",
            )?;
            let rows = stmt.query_map(params![i64::from(GATE_POLICY_REV)], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                ))
            })?;
            let mut worst: HashMap<String, (i64, GateStatus, String, String, i64)> = HashMap::new();
            for row in rows {
                let (gid, seq, st_s, sum, det, ts, exp) = row?;
                let mut st = GateStatus::parse(&st_s).unwrap_or(GateStatus::Pending);
                if st == GateStatus::Pass && exp.is_some_and(|e| e <= now_wall_s) {
                    st = GateStatus::Stale;
                }
                if worst
                    .get(&gid)
                    .is_none_or(|e| (severity(st), seq) > (severity(e.1), e.0))
                {
                    worst.insert(gid, (seq, st, sum, det, ts));
                }
            }
            // A newer result of the ledger before the accounts wins, unless it is better.
            for (gid, row) in worst {
                if latest_by_gate
                    .get(&gid)
                    .is_none_or(|e| row.4 >= e.4 || severity(row.1) > severity(e.1))
                {
                    latest_by_gate.insert(gid, row);
                }
            }
        } else {
            let mut stmt = conn.prepare_cached(
                "SELECT g.gate_id, g.seq, g.status, g.evidence_summary, g.detail, g.verified_wall_s
                 FROM account_gate_audit_seq g
                 INNER JOIN (
                     SELECT gate_id, MAX(seq) AS max_seq FROM account_gate_audit_seq GROUP BY gate_id
                 ) m ON g.gate_id = m.gate_id AND g.seq = m.max_seq",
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
                if latest_by_gate.get(&gid).is_none_or(|e| ts >= e.4) {
                    latest_by_gate.insert(gid, (seq, st, sum, det, ts));
                }
            }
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

    let has_runtime_control: bool = conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='runtimes')",
        )?
        .query_row([], |r| r.get(0))?;
    let v4 = if has_runtime_control {
        read_runtime_views(conn, now_wall_s, policy.settle_cooldown_s.0)?
    } else {
        RuntimeViews::default()
    };

    let (colab_socket_evidence, colab_socket_detail) = match latest_by_gate.get("G4") {
        Some((_, GateStatus::Pass, sum, _, _)) => (SocketEvidenceState::Pass, sum.clone()),
        Some((_, GateStatus::Stale, sum, _, _)) => (SocketEvidenceState::Stale, sum.clone()),
        Some((_, GateStatus::Fail, sum, _, _)) => (SocketEvidenceState::Violation, sum.clone()),
        _ => (
            match colab_socket_state_s.as_str() {
                "PASS" => SocketEvidenceState::Pass,
                "STALE" => SocketEvidenceState::Stale,
                "VIOLATION" => SocketEvidenceState::Violation,
                _ => SocketEvidenceState::Unknown,
            },
            colab_socket_detail,
        ),
    };

    let any_pending_mcu = accounts
        .iter()
        .any(|a| a.monitor.as_ref().is_some_and(|m| m.pending_mcu.0 > 0));
    let any_account_recon =
        reconciliation_pending != 0 || accounts.iter().any(|a| a.reconciliation_pending);
    let settling = ledger_leases
        .iter()
        .any(|l| matches!(l.state, LeaseState::Settling | LeaseState::ReleaseConfirmed))
        || any_pending_mcu;
    let unresolved = any_account_recon
        || ledger_leases
            .iter()
            .any(|l| matches!(l.state, LeaseState::Unknown | LeaseState::StopRequested));
    let cooldown_s = policy.settle_cooldown_s.0 as i64;
    let lease_cooldown = ledger_leases
        .iter()
        .filter(|l| matches!(l.state, LeaseState::Settling | LeaseState::ReleaseConfirmed))
        .filter_map(|l| l.release_confirmed_wall_s)
        .map(|at| at.saturating_add(cooldown_s).saturating_sub(now_wall_s).max(0) as u64)
        .max();
    let timeline_cooldown = v4
        .timelines
        .iter()
        .filter_map(|t| t.cooldown_remaining_s)
        .max();
    let cooldown_remaining_s = lease_cooldown
        .into_iter()
        .chain(timeline_cooldown)
        .max()
        .filter(|&rem| rem > 0);
    let settlement = SettlementStatusView {
        label: if unresolved {
            "Release unverified".into()
        } else if let Some(rem) = cooldown_remaining_s {
            format!("Settlement cooldown ({}m {:02}s left)", rem / 60, rem % 60)
        } else if settling {
            "Awaiting post-cooldown balance read".into()
        } else {
            "No pending local settlement".into()
        },
        cooldown_remaining_s,
        awaiting_balance_refresh: settling,
    };

    let max_combined_rate_mcu_h = policy
        .max_combined_rate_mcu_h
        .0
        .saturating_mul(rate_cap_scale);

    let (admission_state, admission_reason) = if !has_runtime_control {
        let mut reason = String::from("Monitoring only. Runtime control is disabled.");
        if unresolved || settling {
            reason.push_str(&format!(" {}.", settlement.label));
        }
        if let Some(gate) = first_non_pass_gate {
            reason.push_str(&format!(" {gate}."));
        }
        (AdmissionBannerState::Blocked, reason)
    } else if any_account_recon {
        (
            AdmissionBannerState::Blocked,
            "Reconciliation pending.".to_string(),
        )
    } else if !doctor.mac_loopback_ok {
        (
            AdmissionBannerState::Blocked,
            "Mac loopback check failed.".to_string(),
        )
    } else if colab_socket_evidence == SocketEvidenceState::Violation {
        (
            AdmissionBannerState::Blocked,
            "Colab socket violation (G4 FAIL).".to_string(),
        )
    } else if let Some(failed) = gates.iter().find(|g| g.status == GateStatus::Fail) {
        (
            AdmissionBannerState::Blocked,
            format!("Gate {} FAIL.", failed.gate_id),
        )
    } else if v4.alert.is_some() {
        (
            AdmissionBannerState::Blocked,
            "Operator attention required.".to_string(),
        )
    } else if combined_rate > max_combined_rate_mcu_h
        || accounts.iter().any(|a| {
            a.profile.enabled
                && a.duplicate_of_profile_id.is_none()
                && a.combined_rate_mcu_h.0 > a.max_combined_rate_mcu_h.0
        })
    {
        (
            AdmissionBannerState::Blocked,
            "Combined burn rate exceeds cap.".to_string(),
        )
    } else if unresolved || settling {
        (AdmissionBannerState::Hold, format!("{}.", settlement.label))
    } else if !fleet_colab_recorded {
        (
            AdmissionBannerState::Blocked,
            "No current Colab balance reading.".to_string(),
        )
    } else if let Some(floor_acct) = accounts.iter().find(|a| {
        a.profile.enabled
            && a.duplicate_of_profile_id.is_none()
            && a.colab_balance_recorded
            && a.colab_available_mcu <= a.colab_floor_mcu
    }) {
        (
            AdmissionBannerState::Blocked,
            format!(
                "{} at or below {} CU reserve floor.",
                floor_acct.profile.short_code,
                floor_acct.colab_floor_mcu.format_cu_short()
            ),
        )
    } else if accounts.is_empty() && fleet_colab_available_mcu <= MilliCu::SOFT_FLOOR.0 {
        (
            AdmissionBannerState::Blocked,
            format!(
                "Colab balance at or below {} CU reserve floor.",
                MilliCu::SOFT_FLOOR.format_cu_short()
            ),
        )
    } else {
        let ready_accounts: Vec<&str> = accounts
            .iter()
            .filter(|a| {
                a.profile.enabled
                    && a.duplicate_of_profile_id.is_none()
                    && !a.reconciliation_pending
                    && a.colab_balance_recorded
                    && a.colab_available_mcu > a.colab_floor_mcu
                    && a.g1_passed
                    && a.g11_passed
            })
            .map(|a| a.profile.short_code.as_str())
            .collect();
        let allocatable_hw: Vec<String> =
            v4.catalog.iter().filter_map(short_hardware_label).collect();
        if ready_accounts.is_empty() || allocatable_hw.is_empty() {
            (
                AdmissionBannerState::Blocked,
                "Calibration required (run C1 to unlock launches).".to_string(),
            )
        } else if max_combined_rate_mcu_h > 0 && combined_rate >= max_combined_rate_mcu_h {
            (
                AdmissionBannerState::Hold,
                "Combined burn rate cap in use.".to_string(),
            )
        } else {
            let hw_summary = if allocatable_hw.len() > 3 {
                format!(
                    "{}, +{} more",
                    allocatable_hw[..3].join(", "),
                    allocatable_hw.len() - 3
                )
            } else {
                allocatable_hw.join(", ")
            };
            (
                AdmissionBannerState::Allow,
                format!(
                    "Interactive launches ready on {} ({}).",
                    ready_accounts.join(", "),
                    hw_summary
                ),
            )
        }
    };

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

    let active_leases = ledger_leases
        .into_iter()
        .filter(|l| !unnamed.contains(&l.lease_id))
        .collect();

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
        max_combined_rate_mcu_h: MilliCu(max_combined_rate_mcu_h),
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
                policy.gcp_active_ceiling_uusd.0.saturating_mul(fleet_scale),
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
        runtime_leases: v4.leases,
        stop_timelines: v4.timelines,
        settlements: v4.settlements,
        owner_monthly_usage: v4.owner_usage,
        hardware_catalog: v4.catalog,
        pending_approvals: v4.approvals,
        stop_worker_alert: v4.alert,
    })
}

fn short_hardware_label(item: &HardwareCatalogItemView) -> Option<String> {
    if !(item.eligible && item.allocatable) {
        return None;
    }
    let rate = item.calibrated_rate_mcu_h?;
    let mut parts = item.hardware_key.split('/');
    let base = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(_), Some(accel), Some("SHAPE_HIGHMEM"), None) => format!("{accel} HIGHMEM"),
        (Some(_), Some(accel), Some(_), None) => accel.to_string(),
        _ => item.hardware_key.clone(),
    };
    Some(format!("{base} {:.3} CU/h", rate.0 as f64 / 1000.0))
}

/// The Release 2.0 parts of a snapshot.
#[derive(Default)]
struct RuntimeViews {
    leases: Vec<RuntimeLeaseV4View>,
    timelines: Vec<StopTimelineView>,
    settlements: Vec<SettlementRecordView>,
    owner_usage: Vec<OwnerMonthlyUsageView>,
    catalog: Vec<HardwareCatalogItemView>,
    approvals: Vec<ApprovalSummaryView>,
    alert: Option<String>,
}

fn lease_view(lease: &RuntimeLeaseRecord) -> RuntimeLeaseV4View {
    RuntimeLeaseV4View {
        lease_id: lease.lease_id.clone(),
        profile_id: lease.profile_id.clone(),
        owner_id: lease.owner_id.clone(),
        lane: LaneKind::parse(&lease.lane),
        hardware_key: lease.hardware_key.clone(),
        workload: lease.workload,
        state: lease.state,
        sleep_policy: lease.sleep_policy,
        rate_max_mcu_h: lease.rate_max_mcu_h,
        reserved_mcu: lease.reserved_mcu,
        ttl_s: lease.ttl_s,
        tail_s: lease.tail_s,
        created_wall_s: lease.created_wall_s,
        deadline_wall_s: lease.deadline_wall_s,
        stop_requested_wall_s: lease.stop_requested_wall_s,
        release_confirmed_wall_s: lease.release_confirmed_wall_s,
        quarantined: lease.quarantined,
        verified_subject_id: lease.verified_subject_id.clone(),
        runtime_id: lease.runtime_id.clone(),
        image_version: lease.image_version.clone(),
        job_label: lease.job_label.clone(),
    }
}

fn optional_wall(
    conn: &Connection,
    sql: &str,
    parameters: impl rusqlite::Params,
) -> Result<Option<i64>, StoreError> {
    Ok(conn
        .prepare_cached(sql)?
        .query_row(parameters, |r| r.get::<_, Option<i64>>(0))
        .optional()?
        .flatten())
}

/// The progress of one stop. Each stage comes only from its own stored evidence: a later stage
/// never fills in an earlier one.
fn stop_timeline(
    conn: &Connection,
    lease: &RuntimeLeaseRecord,
    now_wall_s: i64,
    cooldown_s: u64,
) -> Result<StopTimelineView, StoreError> {
    let id = lease.lease_id.as_str();
    let cooldown = i64::try_from(cooldown_s).unwrap_or(i64::MAX);
    let mut events = Vec::new();
    let mut reached = |stage, wall_s: Option<i64>| {
        if let Some(wall_s) = wall_s {
            events.push(StopStageEventView { stage, wall_s });
        }
    };
    reached(StopStage::StopRequested, lease.stop_requested_wall_s);
    let mut recorded = optional_wall(
        conn,
        "SELECT MIN(created_wall_s) FROM effect_outbox
         WHERE lease_id = ?1
           AND effect_kind IN ('UNASSIGN_RUNTIME', 'EMERGENCY_KILL', 'STOP_RUNTIME')",
        params![id],
    )?;
    // A stop that cancels an unsent create leaves no stop command, only the closed start.
    if recorded.is_none() && lease.state == LeaseState::Voided {
        recorded = optional_wall(
            conn,
            "SELECT updated_wall_s FROM effect_outbox
             WHERE lease_id = ?1 AND effect_kind = 'START_RUNTIME' AND status = 'ACKED'",
            params![id],
        )?;
    }
    reached(StopStage::StopRecorded, recorded);
    reached(
        StopStage::ProviderAccepted,
        optional_wall(
            conn,
            "SELECT MIN(updated_wall_s) FROM provider_operations
             WHERE lease_id = ?1 AND op_kind = 'DELETE' AND state IN ('ACCEPTED', 'SUCCEEDED')",
            params![id],
        )?,
    );
    reached(
        StopStage::RemovalConfirmed,
        optional_wall(
            conn,
            "SELECT COALESCE(last_absent_check_wall_s, last_seen_wall_s) FROM runtimes
             WHERE lease_id = ?1 AND state = 'REMOVAL_CONFIRMED'",
            params![id],
        )?,
    );
    if let (Some(released), Some(subject)) =
        (lease.release_confirmed_wall_s, &lease.verified_subject_id)
    {
        reached(
            StopStage::PostCooldownObserved,
            optional_wall(
                conn,
                "SELECT MIN(checked_wall_s) FROM colab_checks
                 WHERE profile_id = ?1 AND account_id = ?2 AND success = 1
                   AND checked_wall_s >= ?3",
                params![lease.profile_id, subject, released.saturating_add(cooldown)],
            )?,
        );
    }
    reached(
        StopStage::SettlementResolved,
        optional_wall(
            conn,
            "SELECT resolved_wall_s FROM settlements WHERE lease_id = ?1",
            params![id],
        )?,
    );

    let (deletes, accepted): (bool, bool) = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM provider_operations
                       WHERE lease_id = ?1 AND op_kind = 'DELETE'),
                EXISTS(SELECT 1 FROM provider_operations
                       WHERE lease_id = ?1 AND op_kind = 'DELETE'
                         AND state IN ('ACCEPTED', 'SUCCEEDED'))",
        params![id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let attempts: i64 = conn.query_row(
        "SELECT COALESCE(MAX(attempts), 0) FROM effect_outbox
         WHERE lease_id = ?1
           AND effect_kind IN ('UNASSIGN_RUNTIME', 'EMERGENCY_KILL', 'STOP_RUNTIME')",
        params![id],
        |r| r.get(0),
    )?;
    let failing = stop_effects_in(conn)?
        .iter()
        .any(|e| e.lease_id == id && e.consecutive_failures >= STOP_ALERT_FAILURES);
    let open = !lease.state.is_terminal();
    let cooldown_remaining_s = lease
        .release_confirmed_wall_s
        .filter(|_| {
            matches!(
                lease.state,
                LeaseState::ReleaseConfirmed | LeaseState::Settling
            )
        })
        .map(|at| {
            at.saturating_add(cooldown)
                .saturating_sub(now_wall_s)
                .max(0) as u64
        });
    Ok(StopTimelineView {
        lease_id: lease.lease_id.clone(),
        events,
        provider_acceptance_not_observed: deletes && !accepted,
        attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
        manual_action_required: open
            && (failing || lease.quarantined || lease.ready_for_absent_confirmation(now_wall_s)),
        cooldown_remaining_s,
    })
}

/// What a person must know now: a stop that the daemon cannot confirm, a create that needs a
/// decision, or a lease that it cannot watch.
fn operator_alert(
    conn: &Connection,
    open: &[RuntimeLeaseRecord],
    now_wall_s: i64,
) -> Result<Option<String>, StoreError> {
    let effects = stop_effects_in(conn)?;
    let mut alerts = Vec::new();
    // First, so that the limit of three alerts never drops it.
    for effect in effects.iter().filter(|e| e.reappeared) {
        alerts.push(format!(
            "The removed runtime of {} appeared again. Check Google Colab.",
            effect.lease_id
        ));
    }
    for lease in open {
        let id = lease.lease_id.as_str();
        let stopped = lease.stop_requested_wall_s.is_some();
        if let Some(effect) = effects
            .iter()
            .find(|e| e.lease_id == id && e.consecutive_failures >= STOP_ALERT_FAILURES)
        {
            alerts.push(format!(
                "Stop not confirmed for {id} after {} attempts. Check it in Google Colab.",
                effect.attempts
            ));
        } else if lease.ready_for_absent_confirmation(now_wall_s) {
            alerts.push(format!(
                "No runtime seen for {id}. Check Google Colab, then confirm its absence."
            ));
        } else if stopped && lease.quarantined {
            alerts.push(format!(
                "{id} is from before runtime control. Stop it in Google Colab."
            ));
        }
    }
    for lease in open {
        if lease.deadline_wall_s.is_none()
            || lease.quarantined
            || !matches!(
                lease.state,
                LeaseState::Starting | LeaseState::Active | LeaseState::Unknown
            )
        {
            continue;
        }
        let Some(subject) = &lease.verified_subject_id else {
            continue;
        };
        let last = optional_wall(
            conn,
            "SELECT MAX(checked_wall_s) FROM colab_checks
             WHERE profile_id = ?1 AND account_id = ?2 AND success = 1",
            params![lease.profile_id, subject],
        )?;
        let since = last.map_or(lease.created_wall_s, |at| at.max(lease.created_wall_s));
        let blind_s = now_wall_s.saturating_sub(since);
        if blind_s >= BLIND_ALERT_S {
            alerts.push(format!(
                "No verified account reading for {} for {blind_s} s.",
                lease.lease_id
            ));
        }
    }
    alerts.truncate(3);
    Ok((!alerts.is_empty()).then(|| alerts.join(" ")))
}

fn read_runtime_views(
    conn: &Connection,
    now_wall_s: i64,
    cooldown_s: u64,
) -> Result<RuntimeViews, StoreError> {
    let open = read_runtime_leases(conn, None)?;

    let stopped: Vec<String> = {
        let mut stmt = conn.prepare_cached(
            "SELECT lease_id FROM leases WHERE stop_requested_wall_s IS NOT NULL
             ORDER BY state IN ('RELEASED','VOIDED'), stop_requested_wall_s DESC, lease_id
             LIMIT ?1",
        )?;
        stmt.query_map([STOP_TIMELINE_LIMIT], |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    let mut timelines = Vec::with_capacity(stopped.len());
    for id in stopped {
        if let Some(lease) = read_runtime_leases(conn, Some(&id))?.pop() {
            timelines.push(stop_timeline(conn, &lease, now_wall_s, cooldown_s)?);
        }
    }

    let settlements = {
        let mut stmt = conn.prepare_cached(
            "SELECT settlement_id, lease_id, profile_id, owner_id, reserved_mcu, estimated_mcu,
                    observed_delta_mcu, settled_mcu, unresolved_mcu, unattributed_mcu,
                    resolved_wall_s
             FROM settlements
             ORDER BY resolved_wall_s IS NULL DESC, created_wall_s DESC, lease_id LIMIT ?1",
        )?;
        stmt.query_map([SETTLEMENT_LIMIT], |r| {
            Ok(SettlementRecordView {
                settlement_id: r.get(0)?,
                lease_id: r.get(1)?,
                profile_id: r.get(2)?,
                owner_id: r.get(3)?,
                reserved_mcu: MilliCu(r.get(4)?),
                estimated_mcu: MilliCu(r.get(5)?),
                observed_delta_mcu: r.get::<_, Option<i64>>(6)?.map(MilliCu),
                settled_mcu: MilliCu(r.get(7)?),
                unresolved_mcu: MilliCu(r.get(8)?),
                unattributed_mcu: MilliCu(r.get(9)?),
                resolved_wall_s: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    // One query for all projects, because this runs for every published snapshot. The terms are
    // those of `owner_remaining_mcu_for_period`.
    let period = budget_period_utc(now_wall_s);
    let owner_usage = {
        let mut stmt = conn.prepare_cached(
            "SELECT o.owner_id, o.colab_limit_mcu, COALESCE(u.settled_mcu, 0),
                    COALESCE(u.unresolved_mcu, 0), COALESCE(r.reserved_mcu, 0)
             FROM owner_budgets o
             LEFT JOIN owner_monthly_usage u
                    ON u.owner_id = o.owner_id AND u.budget_period = ?1
             LEFT JOIN (
                 SELECT l.owner_id, SUM(MAX(
                        l.reserved_mcu - COALESCE(s.settled_mcu + s.unresolved_mcu, 0), 0))
                        AS reserved_mcu
                 FROM leases l LEFT JOIN settlements s ON s.lease_id = l.lease_id
                 WHERE l.state NOT IN ('RELEASED','VOIDED')
                 GROUP BY l.owner_id
             ) r ON r.owner_id = o.owner_id
             ORDER BY o.colab_limit_mcu DESC, o.owner_id",
        )?;
        stmt.query_map(params![period], |row| {
            let (limit, settled, unresolved, reserved): (i64, i64, i64, i64) =
                (row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?);
            Ok(OwnerMonthlyUsageView {
                owner_id: row.get(0)?,
                month: period.clone(),
                colab_settled_mcu: MilliCu(settled),
                colab_reserved_mcu: MilliCu(reserved),
                colab_unresolved_mcu: MilliCu(unresolved),
                colab_limit_mcu: MilliCu(limit),
                colab_remaining_mcu: MilliCu(
                    limit
                        .saturating_sub(settled)
                        .saturating_sub(unresolved)
                        .saturating_sub(reserved)
                        .max(0),
                ),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let catalog = {
        let mut stmt = conn.prepare_cached(
            "SELECT hardware_key, lane, eligible, allocatable, calibrated_rate_mcu_h,
                    observed_vram_mb, rate_observed_wall_s
             FROM hardware_catalog ORDER BY hardware_key LIMIT 64",
        )?;
        stmt.query_map([], |r| {
            Ok(HardwareCatalogItemView {
                hardware_key: r.get(0)?,
                lane: r
                    .get::<_, Option<String>>(1)?
                    .and_then(|lane| LaneKind::parse(&lane)),
                eligible: r.get(2)?,
                allocatable: r.get(3)?,
                calibrated_rate_mcu_h: r.get::<_, Option<i64>>(4)?.map(MilliCu),
                observed_vram_mb: r
                    .get::<_, Option<i64>>(5)?
                    .and_then(|mb| u64::try_from(mb).ok()),
                rate_observed_wall_s: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let approvals = {
        let mut stmt = conn.prepare_cached(
            "SELECT approval_id, kind, profile_id, owner_id, hardware_key, max_ttl_s,
                    max_reservation_mcu, expires_wall_s, diagnostic_sha256
             FROM approvals
             WHERE consumed_by_lease_id IS NULL AND revoked_wall_s IS NULL
               AND expires_wall_s > ?1
             ORDER BY created_wall_s DESC, approval_id LIMIT 32",
        )?;
        stmt.query_map([now_wall_s], |r| {
            Ok(ApprovalSummaryView {
                approval_id: r.get(0)?,
                kind: if r.get::<_, String>(1)? == "CALIBRATION" {
                    ApprovalKind::Calibration
                } else {
                    ApprovalKind::Runtime
                },
                profile_id: r.get(2)?,
                owner_id: r.get(3)?,
                hardware_key: r.get(4)?,
                max_ttl_s: Seconds(r.get::<_, i64>(5)?.max(0) as u64),
                max_reservation_mcu: MilliCu(r.get(6)?),
                expires_wall_s: r.get(7)?,
                consumed_by_lease_id: None,
                diagnostic_sha256: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    Ok(RuntimeViews {
        alert: operator_alert(conn, &open, now_wall_s)?,
        leases: open.iter().map(lease_view).collect(),
        timelines,
        settlements,
        owner_usage,
        catalog,
        approvals,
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

/// How far a gate status is from a pass, for the status that a display of several results shows.
const fn severity(status: GateStatus) -> u8 {
    match status {
        GateStatus::Pass => 0,
        GateStatus::Pending => 1,
        GateStatus::Stale => 2,
        GateStatus::Fail => 3,
    }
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
