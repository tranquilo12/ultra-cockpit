use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use rusqlite::{Connection, OpenFlags};
use ultra_contract::{
    AdmissionBannerState, AgyQuotaView, AllowanceSummaryView, AuditEventView, BenchReceiptView,
    CockpitSnapshot, ColabApiStatusView, DoctorReport, GateRecordView, GateStatus, GcpBillingView,
    LeaseView, LiveServiceProbeView, OutboxItemView, OwnerBudgetView, PROTOCOL_VERSION,
    SearchHitView, SettlementStatusView, SocketEvidenceState,
};
use ultra_domain::{
    Accelerator, AdmissionPolicy, BenchVerdict, DataTier, FlowCredits, LaneKind, LeaseState,
    MicroUsd, MilliCu, Provenance, Seconds,
};

use crate::StoreError;

/// Typed live telemetry cached in daemon memory to bypass JSON serialize/deserialize on every snapshot.
#[derive(Debug, Clone, Default)]
pub struct InMemoryTelemetry {
    pub agy_quota: Option<AgyQuotaView>,
    pub gcp_billing: Option<GcpBillingView>,
    pub local_services: Vec<LiveServiceProbeView>,
    pub colab_api: Option<ColabApiStatusView>,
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

    let (
        observed_balance_mcu,
        balance_observed_wall_s,
        oldest_tranche_age_days,
        reconciliation_pending,
        last_release_confirmed_wall_s,
        colab_socket_state_s,
        colab_socket_detail,
        colab_balance_recorded,
    ): (i64, i64, i64, i64, Option<i64>, String, String, bool) = match conn
        .prepare_cached(
            "SELECT observed_balance_mcu, balance_observed_wall_s, oldest_tranche_age_days,
                    reconciliation_pending, last_release_confirmed_wall_s, colab_socket_state,
                    colab_socket_detail, colab_balance_recorded
             FROM ledger_state WHERE id = 1",
        )
        .and_then(|mut s| {
            s.query_row([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get::<_, i64>(7)? != 0,
                ))
            })
        }) {
        Ok(row) => row,
        Err(_) => {
            // Backward-compatible fallback for pre-v3 read-only DBs.
            let (ob, bw, age, rp, lrc, css, csd): (
                i64,
                i64,
                i64,
                i64,
                Option<i64>,
                String,
                String,
            ) = conn.query_row(
                "SELECT observed_balance_mcu, balance_observed_wall_s, oldest_tranche_age_days,
                        reconciliation_pending, last_release_confirmed_wall_s, colab_socket_state,
                        colab_socket_detail
                 FROM ledger_state WHERE id = 1",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )?;
            let recorded: bool = conn.query_row(
                "SELECT COALESCE((SELECT 1 FROM audit_events
                  WHERE wall_s = ?1 AND summary GLOB 'Colab balance refreshed: *'
                  ORDER BY event_id DESC LIMIT 1), 0)",
                [bw],
                |r| r.get(0),
            )?;
            (ob, bw, age, rp, lrc, css, csd, recorded)
        }
    };

    let mut active_leases = Vec::new();
    let mut combined_rate: i64 = 0;
    {
        let mut stmt = conn.prepare_cached(
            "SELECT lease_id, owner_id, lane, accelerator, state, rate_max_mcu_h, 
                    reserved_mcu, ttl_s, tail_s, created_wall_s, release_confirmed_wall_s, job_label 
             FROM leases WHERE state <> 'RELEASED' ORDER BY lane ASC, created_wall_s ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, i64>(9)?,
                r.get::<_, Option<i64>>(10)?,
                r.get::<_, String>(11)?,
            ))
        })?;
        for row in rows {
            let (id, owner, lane_s, acc_s, st_s, rate, res, ttl, tail, created, rel, job) = row?;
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
            Ok(OwnerBudgetView {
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

    let (local_gcp_spent_uusd, local_reserved_uusd, local_gcp_hourly_uusd): (i64, i64, i64) = {
        let mut stmt = conn.prepare_cached(
            "SELECT
                COALESCE(SUM(CASE WHEN state='SETTLED' THEN settled_uusd ELSE reserved_uusd END), 0),
                COALESCE(SUM(CASE WHEN state='RESERVED' THEN reserved_uusd ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN created_wall_s >= ?1 THEN (CASE WHEN state='SETTLED' THEN settled_uusd ELSE reserved_uusd END) ELSE 0 END), 0)
             FROM gcp_spend_ledger WHERE state <> 'CANCELLED'",
        )?;
        stmt.query_row([now_wall_s.saturating_sub(3_600)], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
    };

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
    let gcp_spent_uusd = match gcp_billing.as_ref().filter(|b| b.error.is_none()) {
        Some(b) => b
            .gross_uusd
            .0
            .saturating_add(local_reserved_uusd)
            .max(local_gcp_spent_uusd),
        None => local_gcp_spent_uusd,
    };
    let gcp_hourly_uusd = match gcp_billing.as_ref().filter(|b| b.error.is_none()) {
        Some(b) => b.hourly_gross_uusd.0.max(local_gcp_hourly_uusd),
        None => local_gcp_hourly_uusd,
    };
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

    // Derive settlement status
    let has_stopping = active_leases
        .iter()
        .any(|l| l.state == LeaseState::StopRequested);
    let has_unknown = active_leases.iter().any(|l| l.state == LeaseState::Unknown);
    let settlement = if has_stopping {
        SettlementStatusView {
            label: "Await release".to_string(),
            cooldown_remaining_s: None,
            awaiting_balance_refresh: false,
        }
    } else if let Some(rel_wall) = last_release_confirmed_wall_s {
        let ready_at = rel_wall.saturating_add(policy.settle_cooldown_s.0 as i64);
        if now_wall_s < ready_at {
            let rem = (ready_at - now_wall_s) as u64;
            SettlementStatusView {
                label: format!("Settling {rem}s"),
                cooldown_remaining_s: Some(rem),
                awaiting_balance_refresh: true,
            }
        } else if balance_observed_wall_s < ready_at {
            SettlementStatusView {
                label: "Await balance".to_string(),
                cooldown_remaining_s: Some(0),
                awaiting_balance_refresh: true,
            }
        } else {
            SettlementStatusView {
                label: "Settled".to_string(),
                cooldown_remaining_s: None,
                awaiting_balance_refresh: false,
            }
        }
    } else {
        SettlementStatusView {
            label: "Clear".to_string(),
            cooldown_remaining_s: None,
            awaiting_balance_refresh: false,
        }
    };

    // Derive top-level operational admission banner (Operational State First!).
    let ledger_age_s = now_wall_s.saturating_sub(balance_observed_wall_s).max(0) as u64;
    let day83_unlocked = oldest_tranche_age_days >= i64::from(policy.fifo_unlock_age_days);
    let active_cap = if day83_unlocked {
        MilliCu(960_000)
    } else {
        MilliCu(920_000)
    };
    let floor_mcu = if day83_unlocked {
        policy.hard_cliff_mcu
    } else {
        MilliCu::SOFT_FLOOR
    };

    let (admission_state, admission_reason) = if !daemon_connected {
        (
            AdmissionBannerState::Blocked,
            "Daemon offline (read-only diagnostics)".to_string(),
        )
    } else if colab_socket_evidence == SocketEvidenceState::Violation {
        (
            AdmissionBannerState::Blocked,
            "Zero-Port socket violation detected".to_string(),
        )
    } else if reconciliation_pending != 0 || has_unknown {
        (
            AdmissionBannerState::Hold,
            "Reconciliation pending after sleep/interruption".to_string(),
        )
    } else if has_stopping {
        (
            AdmissionBannerState::Hold,
            "Release confirmation pending".to_string(),
        )
    } else if settlement.cooldown_remaining_s.is_some() || settlement.awaiting_balance_refresh {
        (
            AdmissionBannerState::Hold,
            format!("Settlement active ({})", settlement.label),
        )
    } else if combined_rate > policy.max_combined_rate_mcu_h.0 {
        (
            AdmissionBannerState::Blocked,
            format!("Combined rate {combined_rate} > 18,000 mCU/h"),
        )
    } else if observed_balance_mcu <= floor_mcu.0 {
        (
            AdmissionBannerState::Blocked,
            format!(
                "Balance {} <= {} CU floor",
                MilliCu(observed_balance_mcu).format_cu_short(),
                floor_mcu.format_cu_short()
            ),
        )
    } else if let Some(ref g) = first_non_pass_gate {
        (
            AdmissionBannerState::Blocked,
            format!("Gate {g} blocks production compute"),
        )
    } else if !colab_balance_recorded {
        (
            AdmissionBannerState::Hold,
            "No Colab balance on record".to_owned(),
        )
    } else if ledger_age_s > policy.max_balance_age_s.0 {
        (
            AdmissionBannerState::Hold,
            format!("Stale balance observation ({}s)", ledger_age_s),
        )
    } else {
        (
            AdmissionBannerState::Allow,
            "All 12 gates current; reserves healthy".to_string(),
        )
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

    let elapsed_tenths = (start.elapsed().as_micros() / 100).min(u32::MAX as u128) as u32;

    Ok(CockpitSnapshot {
        protocol_version: PROTOCOL_VERSION,
        snapshot_seq,
        captured_wall_s: now_wall_s,
        ledger_age_s,
        daemon_connected,
        reconciliation_pending: reconciliation_pending != 0,
        admission_state,
        admission_reason,
        mac_binding_status,
        colab_socket_evidence,
        colab_socket_detail,
        active_leases,
        combined_rate_mcu_h: MilliCu(combined_rate),
        max_combined_rate_mcu_h: policy.max_combined_rate_mcu_h,
        outbox_pending,
        settlement,
        allowances: AllowanceSummaryView {
            colab_balance_recorded,
            colab_available_mcu: MilliCu(observed_balance_mcu),
            colab_active_cap_mcu: active_cap,
            colab_floor_mcu: floor_mcu,
            colab_day83_unlocked: day83_unlocked,
            oldest_tranche_age_days: oldest_tranche_age_days as u16,
            gcp_spent_uusd: MicroUsd(gcp_spent_uusd),
            gcp_active_cap_uusd: policy.gcp_active_ceiling_uusd,
            gcp_hourly_uusd: MicroUsd(gcp_hourly_uusd),
            gcp_hourly_stop_uusd: policy.gcp_hourly_stop_uusd,
            flow_video_used: FlowCredits(total_fv_used),
            flow_video_cap: FlowCredits(9_500),
            flow_music_used: FlowCredits(total_fm_used),
            flow_music_cap: FlowCredits(29_000),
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
        colab_api,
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
