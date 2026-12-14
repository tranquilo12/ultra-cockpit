use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use ultra_contract::{GateStatus, KillOutcome};
use ultra_domain::{
    Accelerator, AdmissionInput, AdmissionPolicy, BenchReceipt, DataTier, LeaseState, MicroUsd,
    MilliCu, Provenance, Seconds, TaintLabel, admission::ActiveLeaseSummary,
    admission::evaluate_admission,
};

use crate::{
    NewOutboxEffect, OutboxStatus, PendingOutboxItem, StoreError, append_audit_event,
    enqueue_effect, mark_effect_status, verify_and_apply_migrations,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode {
    CreateOrOpen,
    ExistingOnly,
}

/// Exclusive single-writer handle for `cockpit.db` (owned strictly by `ultra-daemon` or offline init/tests).
pub struct LedgerWriter {
    conn: Connection,
    path: Option<PathBuf>,
    schema_version: i64,
}

impl LedgerWriter {
    pub fn open_file(
        path: impl AsRef<Path>,
        mode: OpenMode,
        now_wall_s: i64,
    ) -> Result<Self, StoreError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        if mode == OpenMode::CreateOrOpen {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
        let mut conn = Connection::open_with_flags(path, flags)?;
        Self::configure_and_verify_pragmas(&conn, true)?;
        let schema_version = verify_and_apply_migrations(&mut conn, now_wall_s)?;
        Ok(Self {
            conn,
            path: Some(path.to_path_buf()),
            schema_version,
        })
    }

    pub fn open_in_memory(now_wall_s: i64) -> Result<Self, StoreError> {
        let mut conn = Connection::open_in_memory()?;
        Self::configure_and_verify_pragmas(&conn, false)?;
        let schema_version = verify_and_apply_migrations(&mut conn, now_wall_s)?;
        Ok(Self {
            conn,
            path: None,
            schema_version,
        })
    }

    fn configure_and_verify_pragmas(
        conn: &Connection,
        require_wal: bool,
    ) -> Result<(), StoreError> {
        conn.set_prepared_statement_cache_capacity(64);
        conn.busy_timeout(std::time::Duration::from_millis(250))?;
        if require_wal {
            let jm: String = conn
                .pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0))?;
            if !jm.eq_ignore_ascii_case("wal") {
                return Err(StoreError::PragmaVerificationFailed {
                    pragma: "journal_mode",
                    expected: "wal",
                    actual: jm,
                });
            }
            conn.pragma_update(None, "mmap_size", 67_108_864i64)?;
        }
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        conn.pragma_update(None, "cache_size", -16_000i64)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "recursive_triggers", "ON")?;
        conn.pragma_update(None, "trusted_schema", "OFF")?;

        let fk: i64 = conn.pragma_query_value(None, "foreign_keys", |r| r.get(0))?;
        if fk != 1 {
            return Err(StoreError::PragmaVerificationFailed {
                pragma: "foreign_keys",
                expected: "1",
                actual: fk.to_string(),
            });
        }
        let rt: i64 = conn.pragma_query_value(None, "recursive_triggers", |r| r.get(0))?;
        if rt != 1 {
            return Err(StoreError::PragmaVerificationFailed {
                pragma: "recursive_triggers",
                expected: "1",
                actual: rt.to_string(),
            });
        }
        let ts: i64 = conn.pragma_query_value(None, "trusted_schema", |r| r.get(0))?;
        if ts != 0 {
            return Err(StoreError::PragmaVerificationFailed {
                pragma: "trusted_schema",
                expected: "0",
                actual: ts.to_string(),
            });
        }
        Ok(())
    }

    pub fn schema_version(&self) -> i64 {
        self.schema_version
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn sqlite_version(&self) -> Result<String, StoreError> {
        Ok(self
            .conn
            .query_row("SELECT sqlite_version()", [], |r| r.get(0))?)
    }

    /// Expose connection strictly for DDL/trigger verification harnesses.
    pub fn raw_connection(&self) -> &Connection {
        &self.conn
    }

    /// Atomic `BEGIN IMMEDIATE` Colab admission evaluation + lease + `effect_outbox` commit.
    #[allow(clippy::too_many_arguments)]
    pub fn admit_lease(
        &mut self,
        policy: &AdmissionPolicy,
        idempotency_key: &str,
        lease_id: &str,
        owner_id: &str,
        accelerator: Accelerator,
        ttl_s: Seconds,
        requested_tail_s: Option<Seconds>,
        job_label: &str,
        replacing_lease_id: Option<&str>,
        now_wall_s: i64,
    ) -> Result<(Option<String>, ultra_domain::AdmissionDecision), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Idempotent replay: if this idempotency_key already created a lease, return it cleanly.
        if let Ok(existing_lease_id) = tx.query_row(
            "SELECT lease_id FROM leases WHERE idempotency_key = ?1",
            params![idempotency_key],
            |r| r.get::<_, String>(0),
        ) {
            let rate: i64 = tx.query_row(
                "SELECT rate_max_mcu_h FROM leases WHERE lease_id = ?1",
                params![existing_lease_id],
                |r| r.get(0),
            )?;
            let reserved: i64 = tx.query_row(
                "SELECT reserved_mcu FROM leases WHERE lease_id = ?1",
                params![existing_lease_id],
                |r| r.get(0),
            )?;
            let tail: i64 = tx.query_row(
                "SELECT tail_s FROM leases WHERE lease_id = ?1",
                params![existing_lease_id],
                |r| r.get(0),
            )?;
            tx.commit()?;
            return Ok((
                Some(existing_lease_id),
                ultra_domain::AdmissionDecision {
                    allowed: true,
                    effective_tail_s: Seconds(tail as u64),
                    proposed_reserved_mcu: MilliCu(reserved),
                    combined_rate_mcu_h: MilliCu(rate),
                    overrun_exposure_mcu: MilliCu::ZERO,
                    required_floor_mcu: policy.hard_cliff_mcu,
                    projected_post_admission_mcu: policy.hard_cliff_mcu,
                    projected_worst_case_after_overrun_mcu: policy.hard_cliff_mcu,
                    reasons: vec![],
                },
            ));
        }

        let (
            observed_balance_mcu,
            balance_observed_wall_s,
            expiring_tranche_mcu,
            oldest_tranche_age_days,
            unsettled_delayed_charges_mcu,
            reconciliation_pending,
            last_release_confirmed_wall_s,
        ): (i64, i64, i64, i64, i64, i64, Option<i64>) = tx.query_row(
            "SELECT observed_balance_mcu, balance_observed_wall_s, expiring_tranche_mcu, 
                    oldest_tranche_age_days, unsettled_delayed_charges_mcu, reconciliation_pending, 
                    last_release_confirmed_wall_s 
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

        let (owner_limit, owner_used): (i64, i64) = tx
            .query_row(
                "SELECT colab_limit_mcu, colab_used_mcu FROM owner_budgets WHERE owner_id = ?1",
                params![owner_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| StoreError::OwnerNotFound(owner_id.to_string()))?;

        let mut active_leases = Vec::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT lease_id, lane, accelerator, state, rate_max_mcu_h, reserved_mcu, release_confirmed_wall_s 
                 FROM leases WHERE state <> 'RELEASED'",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                ))
            })?;
            for row in rows {
                let (id, lane_s, acc_s, st_s, rate, res, rel) = row?;
                let lane = ultra_domain::LaneKind::parse(&lane_s)
                    .ok_or_else(|| StoreError::Domain(format!("invalid lane in db: {lane_s}")))?;
                let acc = Accelerator::parse(&acc_s)
                    .ok_or_else(|| StoreError::Domain(format!("invalid acc in db: {acc_s}")))?;
                let st = LeaseState::parse(&st_s)
                    .ok_or_else(|| StoreError::Domain(format!("invalid state in db: {st_s}")))?;
                active_leases.push(ActiveLeaseSummary {
                    lease_id: id,
                    lane,
                    accelerator: acc,
                    state: st,
                    rate_max_mcu_h: MilliCu(rate),
                    reserved_mcu: MilliCu(res),
                    release_confirmed_wall_s: rel,
                });
            }
        }

        // Check live gate status (latest record per gate G1..G12)
        let (gates_g1_g3_passed, all_12_gates_current) = Self::read_gate_readiness(&tx)?;

        let input = AdmissionInput {
            now_wall_s,
            observed_balance_mcu: MilliCu(observed_balance_mcu),
            balance_observed_wall_s,
            expiring_tranche_mcu: MilliCu(expiring_tranche_mcu),
            oldest_fifo_tranche_age_days: oldest_tranche_age_days as u16,
            unsettled_delayed_charges_mcu: MilliCu(unsettled_delayed_charges_mcu),
            active_leases,
            last_release_confirmed_wall_s,
            reconciliation_pending: reconciliation_pending != 0,
            gates_g1_g3_passed,
            all_12_gates_current,
            proposed_accelerator: accelerator,
            proposed_ttl_s: ttl_s,
            requested_tail_s,
            owner_remaining_mcu: MilliCu((owner_limit - owner_used).max(0)),
            replacing_lease_id: replacing_lease_id.map(str::to_string),
        };

        let decision = evaluate_admission(policy, &input);
        if !decision.allowed {
            append_audit_event(
                &tx,
                now_wall_s,
                "WARN",
                &format!(
                    "Admission REJECTED for {} ({}): {:?}",
                    owner_id,
                    accelerator.short_name(),
                    decision.reasons
                ),
            )?;
            tx.commit()?;
            return Ok((None, decision));
        }

        tx.execute(
            "INSERT INTO leases( 
                lease_id, idempotency_key, owner_id, lane, accelerator, state, 
                rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label 
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'RESERVED', ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                lease_id,
                idempotency_key,
                owner_id,
                accelerator.lane().as_str(),
                accelerator.short_name(),
                accelerator.surged_rate_mcu_h().0,
                ttl_s.0 as i64,
                decision.effective_tail_s.0 as i64,
                decision.proposed_reserved_mcu.0,
                now_wall_s,
                job_label,
            ],
        )?;

        enqueue_effect(
            &tx,
            NewOutboxEffect {
                idempotency_key: &format!("start:{idempotency_key}"),
                lease_id,
                effect_kind: "START_RUNTIME",
                payload_json: &serde_json::json!({
                    "lease_id": lease_id,
                    "accelerator": accelerator.short_name(),
                    "ttl_s": ttl_s.0,
                    "tail_s": decision.effective_tail_s.0,
                })
                .to_string(),
                wall_s: now_wall_s,
            },
        )?;

        append_audit_event(
            &tx,
            now_wall_s,
            "INFO",
            &format!(
                "Lease {} RESERVED ({} {} mCU held, tail {}s)",
                lease_id,
                accelerator.short_name(),
                decision.proposed_reserved_mcu.0,
                decision.effective_tail_s.0
            ),
        )?;

        tx.commit()?;
        Ok((Some(lease_id.to_string()), decision))
    }

    /// Transition a lease state with strict FSM validation.
    pub fn transition_lease(
        &mut self,
        lease_id: &str,
        next: LeaseState,
        wall_s: i64,
        note: &str,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current_s: String = tx
            .query_row(
                "SELECT state FROM leases WHERE lease_id = ?1",
                params![lease_id],
                |r| r.get(0),
            )
            .map_err(|_| StoreError::LeaseNotFound(lease_id.to_string()))?;
        let current = LeaseState::parse(&current_s)
            .ok_or_else(|| StoreError::Domain(format!("unknown state {current_s}")))?;
        if current != next && !current.can_transition_to(next) {
            return Err(StoreError::Domain(format!(
                "illegal lease transition {} -> {}",
                current.as_str(),
                next.as_str()
            )));
        }

        match next {
            LeaseState::ReleaseConfirmed => {
                tx.execute(
                    "UPDATE leases SET state = 'RELEASE_CONFIRMED', release_confirmed_wall_s = ?1 WHERE lease_id = ?2",
                    params![wall_s, lease_id],
                )?;
                tx.execute(
                    "UPDATE ledger_state SET last_release_confirmed_wall_s = MAX(COALESCE(last_release_confirmed_wall_s, 0), ?1) WHERE id = 1",
                    params![wall_s],
                )?;
            }
            LeaseState::Settling => {
                tx.execute(
                    "UPDATE leases SET state = 'SETTLING' WHERE lease_id = ?1",
                    params![lease_id],
                )?;
            }
            LeaseState::Released => {
                // Verify fresh balance observation >= release_confirmed_wall_s + 1200 before releasing.
                let (rel_wall, owner_id, reserved_mcu): (Option<i64>, String, i64) = tx.query_row(
                    "SELECT release_confirmed_wall_s, owner_id, reserved_mcu FROM leases WHERE lease_id = ?1",
                    params![lease_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                let rel_wall = rel_wall.ok_or_else(|| {
                    StoreError::Domain(
                        "cannot release lease without release_confirmed_wall_s".into(),
                    )
                })?;
                let bal_wall: i64 = tx.query_row(
                    "SELECT balance_observed_wall_s FROM ledger_state WHERE id = 1",
                    [],
                    |r| r.get(0),
                )?;
                if bal_wall < rel_wall + 1_200 {
                    return Err(StoreError::Domain(format!(
                        "settlement requires refreshed balance at or after {} (last observed {})",
                        rel_wall + 1_200,
                        bal_wall
                    )));
                }
                tx.execute(
                    "UPDATE leases SET state = 'RELEASED', settled_wall_s = ?1 WHERE lease_id = ?2",
                    params![wall_s, lease_id],
                )?;
                tx.execute(
                    "UPDATE owner_budgets SET colab_used_mcu = colab_used_mcu + ?1 WHERE owner_id = ?2",
                    params![reserved_mcu, owner_id],
                )?;
            }
            _ => {
                tx.execute(
                    "UPDATE leases SET state = ?1 WHERE lease_id = ?2",
                    params![next.as_str(), lease_id],
                )?;
            }
        }

        append_audit_event(
            &tx,
            wall_s,
            if matches!(next, LeaseState::Unknown | LeaseState::StopRequested) {
                "WARN"
            } else {
                "INFO"
            },
            &format!("Lease {lease_id} -> {}: {note}", next.as_str()),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Durable stop / emergency kill request: moves targeted active leases to `STOP_REQUESTED`
    /// and writes durable `effect_outbox` entries in one `BEGIN IMMEDIATE` transaction.
    /// Does NOT start the 1,200 s settlement cooldown until provider release is confirmed!
    pub fn request_stop(
        &mut self,
        idempotency_key: &str,
        target_lease_id: Option<&str>,
        reason: &str,
        wall_s: i64,
    ) -> Result<(KillOutcome, Vec<String>, Vec<i64>), StoreError> {
        self.stop_transaction(idempotency_key, target_lease_id, None, reason, wall_s)
    }

    /// Compare the displayed set and enqueue effects under the same SQLite write lock.
    pub fn stop_targets(
        &mut self,
        key: &str,
        expected: &[String],
        reason: &str,
        wall_s: i64,
    ) -> Result<(KillOutcome, Vec<String>, Vec<i64>), StoreError> {
        self.stop_transaction(key, None, Some(expected), reason, wall_s)
    }

    fn stop_transaction(
        &mut self,
        idempotency_key: &str,
        target_lease_id: Option<&str>,
        expected: Option<&[String]>,
        reason: &str,
        wall_s: i64,
    ) -> Result<(KillOutcome, Vec<String>, Vec<i64>), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let lease_ids: Vec<String> = {
            let mut stmt = tx.prepare_cached(
                "SELECT lease_id FROM leases
                 WHERE state IN ('RESERVED','STARTING','ACTIVE','UNKNOWN','STOP_REQUESTED')
                   AND (?1 IS NULL OR lease_id = ?1) ORDER BY lease_id",
            )?;
            stmt.query_map(params![target_lease_id], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        if let Some(ids) = expected {
            let mut frozen = ids.to_vec();
            frozen.sort_unstable();
            if frozen.is_empty() || frozen != lease_ids {
                return Err(StoreError::Domain(
                    "Stop targets changed. Review the leases again.".into(),
                ));
            }
        }

        if lease_ids.is_empty() {
            append_audit_event(
                &tx,
                wall_s,
                "INFO",
                &format!("Stop requested ({reason}): no active leases to stop"),
            )?;
            tx.commit()?;
            return Ok((KillOutcome::Settled, vec![], vec![]));
        }

        let mut outbox_ids = Vec::new();
        for lid in &lease_ids {
            tx.execute(
                "UPDATE leases SET state = 'STOP_REQUESTED' WHERE lease_id = ?1 AND state <> 'STOP_REQUESTED'",
                params![lid],
            )?;
            let oid = enqueue_effect(
                &tx,
                NewOutboxEffect {
                    idempotency_key: &format!("stop:{idempotency_key}:{lid}"),
                    lease_id: lid,
                    effect_kind: if target_lease_id.is_none()
                        && !(expected.is_some() && lease_ids.len() == 1)
                    {
                        "EMERGENCY_KILL"
                    } else {
                        "UNASSIGN_RUNTIME"
                    },
                    payload_json: &serde_json::json!({
                        "lease_id": lid,
                        "reason": reason,
                    })
                    .to_string(),
                    wall_s,
                },
            )?;
            outbox_ids.push(oid);
        }

        append_audit_event(
            &tx,
            wall_s,
            "CRITICAL",
            &format!(
                "STOP_REQUESTED recorded for {} lease(s) ({reason}); awaiting provider release confirmation",
                lease_ids.len()
            ),
        )?;
        tx.commit()?;
        Ok((KillOutcome::StopRequested, lease_ids, outbox_ids))
    }

    /// Mark an outbox item status after external dispatch/ack.
    pub fn set_outbox_status(
        &mut self,
        outbox_id: i64,
        status: OutboxStatus,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        mark_effect_status(&tx, outbox_id, status, wall_s)?;
        tx.commit()?;
        Ok(())
    }

    /// Record a sleep gap or reboot event: sets `reconciliation_pending = 1`, moves any
    /// `STARTING`/`ACTIVE` leases to `UNKNOWN`, and enqueues durable `RECONCILE_RUNTIME` effects.
    pub fn record_sleep_or_reboot_interruption(
        &mut self,
        boot_uuid: &str,
        uptime_ns: u64,
        monotonic_ns: u64,
        wall_s: i64,
        sleep_gap_s: u64,
        rebooted: bool,
    ) -> Result<Vec<String>, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE ledger_state SET reconciliation_pending = 1, boot_uuid = ?1, last_uptime_ns = ?2, last_monotonic_ns = ?3, last_wall_s = ?4 WHERE id = 1",
            params![boot_uuid, uptime_ns as i64, monotonic_ns as i64, wall_s],
        )?;

        let mut affected = Vec::new();
        let mut previous = Vec::new();
        let mut rate = 0i64;
        {
            let mut stmt = tx.prepare_cached(
                "SELECT lease_id, lane, state, rate_max_mcu_h FROM leases
                 WHERE state IN ('RESERVED','STARTING','ACTIVE','STOP_REQUESTED','UNKNOWN') ORDER BY lane",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let lane: String = row.get(1)?;
                let state: String = row.get(2)?;
                rate += row.get::<_, i64>(3)?;
                previous.push(format!("{lane} {state}"));
                if matches!(state.as_str(), "STARTING" | "ACTIVE" | "STOP_REQUESTED") {
                    affected.push(row.get::<_, String>(0)?);
                }
            }
        }
        let before = if previous.is_empty() {
            "Idle".into()
        } else {
            previous.join(", ")
        };
        append_audit_event(
            &tx,
            wall_s,
            "INFO",
            &format!("Before interruption: {before} | {rate} mCU/h"),
        )?;

        for lid in &affected {
            tx.execute(
                "UPDATE leases SET state = 'UNKNOWN' WHERE lease_id = ?1",
                params![lid],
            )?;
            enqueue_effect(
                &tx,
                NewOutboxEffect {
                    idempotency_key: &format!("reconcile:{wall_s}:{lid}"),
                    lease_id: lid,
                    effect_kind: "RECONCILE_RUNTIME",
                    payload_json: &serde_json::json!({
                        "lease_id": lid,
                        "sleep_gap_s": sleep_gap_s,
                        "rebooted": rebooted,
                    })
                    .to_string(),
                    wall_s,
                },
            )?;
        }

        let kind = if rebooted {
            "reboot"
        } else {
            "macOS sleep gap"
        };
        append_audit_event(
            &tx,
            wall_s,
            "WARN",
            &format!(
                "Detected {kind} ({sleep_gap_s}s): admission held; {} lease(s) marked UNKNOWN for reconciliation",
                affected.len()
            ),
        )?;
        tx.commit()?;
        Ok(affected)
    }

    pub fn update_clock_sample(
        &mut self,
        boot_uuid: &str,
        uptime_ns: u64,
        monotonic_ns: u64,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        // Routine heartbeat checkpoint uses WAL NORMAL sync; interruption/financial tx stay FULL.
        let _ = self.conn.pragma_update(None, "synchronous", "NORMAL");
        let res = (|| -> Result<(), StoreError> {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "UPDATE ledger_state SET boot_uuid = ?1, last_uptime_ns = ?2, last_monotonic_ns = ?3, last_wall_s = ?4 WHERE id = 1",
                params![boot_uuid, uptime_ns as i64, monotonic_ns as i64, wall_s],
            )?;
            tx.commit()?;
            Ok(())
        })();
        let _ = self.conn.pragma_update(None, "synchronous", "FULL");
        res
    }

    /// Return `(lease_id, release_confirmed_wall_s)` for all leases currently in `SETTLING`.
    pub fn settling_leases(&self) -> Result<Vec<(String, i64)>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT lease_id, release_confirmed_wall_s
             FROM leases
             WHERE state = 'SETTLING' AND release_confirmed_wall_s IS NOT NULL
             ORDER BY release_confirmed_wall_s ASC",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Finalize every `SETTLING` lease whose `release_confirmed_wall_s + cooldown_s` has elapsed
    /// AND whose `balance_observed_wall_s >= release_confirmed_wall_s + cooldown_s`.
    pub fn auto_finalize_settled_leases(
        &mut self,
        now_wall_s: i64,
        cooldown_s: u64,
    ) -> Result<Vec<String>, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let bal_wall: i64 = tx.query_row(
            "SELECT balance_observed_wall_s FROM ledger_state WHERE id = 1",
            [],
            |r| r.get(0),
        )?;
        let cooldown = cooldown_s as i64;
        let ready: Vec<(String, String, i64, i64)> = {
            let mut stmt = tx.prepare_cached(
                "SELECT lease_id, owner_id, reserved_mcu, release_confirmed_wall_s
                 FROM leases
                 WHERE state = 'SETTLING' AND release_confirmed_wall_s IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (lid, owner, res, rel_wall) = row?;
                let ready_at = rel_wall.saturating_add(cooldown);
                if now_wall_s >= ready_at && bal_wall >= ready_at {
                    out.push((lid, owner, res, rel_wall));
                }
            }
            out
        };
        if ready.is_empty() {
            tx.commit()?;
            return Ok(Vec::new());
        }
        let mut finalized = Vec::with_capacity(ready.len());
        for (lid, owner_id, reserved_mcu, _rel_wall) in ready {
            tx.execute(
                "UPDATE leases SET state = 'RELEASED', settled_wall_s = ?1 WHERE lease_id = ?2",
                params![now_wall_s, lid],
            )?;
            tx.execute(
                "UPDATE owner_budgets SET colab_used_mcu = colab_used_mcu + ?1 WHERE owner_id = ?2",
                params![reserved_mcu, owner_id],
            )?;
            append_audit_event(
                &tx,
                now_wall_s,
                "INFO",
                &format!("Lease {lid} -> RELEASED: Cooldown elapsed and post-release balance verified"),
            )?;
            finalized.push(lid);
        }
        tx.commit()?;
        Ok(finalized)
    }

    /// Reconcile `UNKNOWN` / `STOP_REQUESTED` leases when live provider probe confirms zero active
    /// runtimes, advancing them cleanly `-> RELEASE_CONFIRMED -> SETTLING` and clearing
    /// `reconciliation_pending`.
    pub fn reconcile_unknown_leases_zero_active(
        &mut self,
        wall_s: i64,
        note: &str,
    ) -> Result<Vec<String>, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let targets: Vec<String> = {
            let mut stmt = tx.prepare_cached(
                "SELECT lease_id FROM leases WHERE state IN ('UNKNOWN', 'STOP_REQUESTED') ORDER BY lease_id",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };
        for lid in &targets {
            tx.execute(
                "UPDATE leases SET state = 'RELEASE_CONFIRMED', release_confirmed_wall_s = ?1 WHERE lease_id = ?2",
                params![wall_s, lid],
            )?;
            tx.execute(
                "UPDATE ledger_state SET last_release_confirmed_wall_s = MAX(COALESCE(last_release_confirmed_wall_s, 0), ?1) WHERE id = 1",
                params![wall_s],
            )?;
            tx.execute(
                "UPDATE leases SET state = 'SETTLING' WHERE lease_id = ?1",
                params![lid],
            )?;
            tx.execute(
                "UPDATE effect_outbox SET status = 'ACKED', updated_wall_s = ?1 WHERE lease_id = ?2 AND status IN ('PENDING','DISPATCHED','FAILED')",
                params![wall_s, lid],
            )?;
            append_audit_event(
                &tx,
                wall_s,
                "INFO",
                &format!("Lease {lid} -> SETTLING: {note}"),
            )?;
        }
        tx.execute(
            "UPDATE ledger_state SET reconciliation_pending = 0 WHERE id = 1",
            [],
        )?;
        append_audit_event(
            &tx,
            wall_s,
            "INFO",
            &format!("Reconciliation complete: {note}"),
        )?;
        tx.commit()?;
        Ok(targets)
    }

    pub fn clear_reconciliation_flag(&mut self, wall_s: i64, note: &str) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let unresolved: i64 = tx.query_row(
            "SELECT COUNT(*) FROM leases WHERE state IN ('UNKNOWN','STOP_REQUESTED')",
            [],
            |r| r.get(0),
        )?;
        if unresolved > 0 {
            return Err(StoreError::Domain(format!(
                "cannot clear reconciliation while {unresolved} lease(s) remain UNKNOWN or STOP_REQUESTED"
            )));
        }
        tx.execute(
            "UPDATE ledger_state SET reconciliation_pending = 0 WHERE id = 1",
            [],
        )?;
        append_audit_event(
            &tx,
            wall_s,
            "INFO",
            &format!("Reconciliation complete: {note}"),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_balance_refresh(
        &mut self,
        balance_mcu: MilliCu,
        observed_wall_s: i64,
        oldest_tranche_age_days: u16,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE ledger_state SET observed_balance_mcu = ?1, balance_observed_wall_s = ?2, oldest_tranche_age_days = ?3, colab_balance_recorded = 1 WHERE id = 1",
            params![balance_mcu.0, observed_wall_s, i64::from(oldest_tranche_age_days)],
        )?;
        append_audit_event(
            &tx,
            observed_wall_s,
            "INFO",
            &format!(
                "Colab balance refreshed: {} CU (oldest tranche {}d)",
                balance_mcu.format_cu(),
                oldest_tranche_age_days
            ),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_gate(
        &mut self,
        gate_id: &str,
        status: GateStatus,
        tail_s_unlocked: Option<u64>,
        evidence_summary: &str,
        detail: &str,
        verified_wall_s: i64,
    ) -> Result<i64, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO gate_audit_seq(gate_id, status, tail_s_unlocked, evidence_summary, detail, verified_wall_s) 
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                gate_id,
                status.as_str(),
                tail_s_unlocked.map(|v| v as i64),
                evidence_summary,
                detail,
                verified_wall_s,
            ],
        )?;
        let seq = tx.last_insert_rowid();
        if gate_id == "G4" {
            let sock = match status {
                GateStatus::Pass => "PASS",
                GateStatus::Fail => "VIOLATION",
                GateStatus::Stale => "STALE",
                GateStatus::Pending => "UNKNOWN",
            };
            tx.execute(
                "UPDATE ledger_state SET colab_socket_state = ?1, colab_socket_detail = ?2 WHERE id = 1",
                params![sock, evidence_summary],
            )?;
        }
        append_audit_event(
            &tx,
            verified_wall_s,
            if status == GateStatus::Fail {
                "CRITICAL"
            } else {
                "INFO"
            },
            &format!(
                "Gate {gate_id} -> {} (#seq {seq}): {evidence_summary}",
                status.as_str()
            ),
        )?;
        tx.commit()?;
        Ok(seq)
    }

    pub fn record_bench_receipt(
        &mut self,
        receipt: &BenchReceipt,
        wall_s: i64,
    ) -> Result<String, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO bench_receipts( 
                receipt_id, model_rev, experiment, kl_divergence, ppl_delta_pct, 
                delta_nll, tier4_passed, tier4_total, created_wall_s 
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                receipt.receipt_id,
                receipt.model_rev,
                receipt.experiment,
                receipt.kl_divergence,
                receipt.ppl_delta_pct,
                receipt.delta_nll,
                i64::from(receipt.tier4_passed),
                i64::from(receipt.tier4_total),
                wall_s,
            ],
        )?;
        let verdict: String = tx.query_row(
            "SELECT verdict FROM bench_receipts WHERE receipt_id = ?1",
            params![receipt.receipt_id],
            |r| r.get(0),
        )?;
        append_audit_event(
            &tx,
            wall_s,
            if verdict == "PASS" { "INFO" } else { "WARN" },
            &format!(
                "Bench receipt {} ({}) -> {}",
                receipt.receipt_id, receipt.experiment, verdict
            ),
        )?;
        tx.commit()?;
        Ok(verdict)
    }

    pub fn reserve_gcp_spend(
        &mut self,
        idempotency_key: &str,
        owner_id: &str,
        project_id: &str,
        route: &str,
        max_cost_uusd: MicroUsd,
        wall_s: i64,
    ) -> Result<i64, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO gcp_spend_ledger( 
                idempotency_key, owner_id, project_id, route, reserved_uusd, state, created_wall_s 
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'RESERVED', ?6)",
            params![
                idempotency_key,
                owner_id,
                project_id,
                route,
                max_cost_uusd.0,
                wall_s
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(id)
    }

    pub fn record_gcp_spend_settled(
        &mut self,
        idempotency_key: &str,
        owner_id: &str,
        project_id: &str,
        route: &str,
        cost_uusd: MicroUsd,
        wall_s: i64,
    ) -> Result<i64, StoreError> {
        if cost_uusd.0 <= 0 {
            return Err(StoreError::Domain(
                "GCP spend delta must be strictly positive".to_string(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE owner_budgets SET gcp_used_uusd = gcp_used_uusd + ?1 WHERE owner_id = ?2",
            params![cost_uusd.0, owner_id],
        )?;
        if updated == 0 {
            return Err(StoreError::OwnerNotFound(owner_id.to_string()));
        }
        tx.execute(
            "INSERT INTO gcp_spend_ledger(
                idempotency_key, owner_id, project_id, route, reserved_uusd, settled_uusd, state, created_wall_s, settled_wall_s
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, 'SETTLED', ?6, ?6)",
            params![idempotency_key, owner_id, project_id, route, cost_uusd.0, wall_s],
        )?;
        let id = tx.last_insert_rowid();
        append_audit_event(
            &tx,
            wall_s,
            "INFO",
            &format!(
                "GCP spend settled ({owner_id} · {route}): {}",
                cost_uusd.format_usd()
            ),
        )?;
        tx.commit()?;
        Ok(id)
    }

    pub fn record_flow_usage(
        &mut self,
        owner_id: &str,
        video_delta: i64,
        music_delta: i64,
        wall_s: i64,
        note: &str,
    ) -> Result<(), StoreError> {
        if video_delta < 0 || music_delta < 0 || (video_delta == 0 && music_delta == 0) {
            return Err(StoreError::Domain(
                "Flow usage delta must have non-negative values with at least one positive credit"
                    .to_string(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE owner_budgets
             SET flow_video_used = flow_video_used + ?1,
                 flow_music_used = flow_music_used + ?2
             WHERE owner_id = ?3",
            params![video_delta, music_delta, owner_id],
        )?;
        if updated == 0 {
            return Err(StoreError::OwnerNotFound(owner_id.to_string()));
        }
        append_audit_event(
            &tx,
            wall_s,
            "INFO",
            &format!(
                "Flow credits recorded ({owner_id}): +{video_delta} video, +{music_delta} music ({note})"
            ),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_telemetry_cache(
        &mut self,
        source_key: &str,
        observed_wall_s: i64,
        ok: bool,
        payload_json: &str,
        audit_note: Option<&str>,
    ) -> Result<(), StoreError> {
        let _ = self.conn.pragma_update(None, "synchronous", "NORMAL");
        let res = (|| -> Result<(), StoreError> {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut stmt = tx.prepare_cached(
                "INSERT INTO live_telemetry_cache(source_key, observed_wall_s, ok, payload_json)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(source_key) DO UPDATE SET
                     observed_wall_s = excluded.observed_wall_s,
                     ok = excluded.ok,
                     payload_json = excluded.payload_json",
            )?;
            stmt.execute(params![
                source_key,
                observed_wall_s,
                i64::from(ok),
                payload_json
            ])?;
            drop(stmt);
            if let Some(note) = audit_note {
                append_audit_event(&tx, observed_wall_s, if ok { "INFO" } else { "WARN" }, note)?;
            }
            tx.commit()?;
            Ok(())
        })();
        let _ = self.conn.pragma_update(None, "synchronous", "FULL");
        res
    }

    pub fn upsert_telemetry_batch(
        &mut self,
        items: &[(&str, i64, bool, &str, Option<&str>)],
    ) -> Result<(), StoreError> {
        if items.is_empty() {
            return Ok(());
        }
        let _ = self.conn.pragma_update(None, "synchronous", "NORMAL");
        let res = (|| -> Result<(), StoreError> {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO live_telemetry_cache(source_key, observed_wall_s, ok, payload_json)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(source_key) DO UPDATE SET
                         observed_wall_s = excluded.observed_wall_s,
                         ok = excluded.ok,
                         payload_json = excluded.payload_json",
                )?;
                for &(source_key, observed_wall_s, ok, payload_json, _) in items {
                    stmt.execute(params![
                        source_key,
                        observed_wall_s,
                        i64::from(ok),
                        payload_json
                    ])?;
                }
            }
            for &(_, observed_wall_s, ok, _, audit_note) in items {
                if let Some(note) = audit_note {
                    append_audit_event(
                        &tx,
                        observed_wall_s,
                        if ok { "INFO" } else { "WARN" },
                        note,
                    )?;
                }
            }
            tx.commit()?;
            Ok(())
        })();
        let _ = self.conn.pragma_update(None, "synchronous", "FULL");
        res
    }

    pub fn pending_outbox_items(&self, limit: usize) -> Result<Vec<PendingOutboxItem>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT outbox_id, lease_id, effect_kind, payload_json, attempts
             FROM effect_outbox
             WHERE status IN ('PENDING', 'FAILED') AND attempts < 5
             ORDER BY outbox_id ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok(PendingOutboxItem {
                outbox_id: r.get(0)?,
                lease_id: r.get(1)?,
                effect_kind: r.get(2)?,
                payload_json: r.get(3)?,
                attempts: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn insert_artifact(
        &mut self,
        artifact_id: &str,
        label: TaintLabel,
        sink: &str,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO artifacts(artifact_id, data_tier, provenance_bits, sink, created_wall_s) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![artifact_id, label.tier.rank(), label.provenance.bits_i64(), sink, wall_s],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn update_artifact_label(
        &mut self,
        artifact_id: &str,
        label: TaintLabel,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE artifacts SET data_tier = ?1, provenance_bits = ?2 WHERE artifact_id = ?3",
            params![label.tier.rank(), label.provenance.bits_i64(), artifact_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn add_lineage(
        &mut self,
        parent_id: &str,
        child_id: &str,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO artifact_lineage(parent_id, child_id, created_wall_s) VALUES (?1, ?2, ?3)",
            params![parent_id, child_id, wall_s],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn read_clock_state(&self) -> Result<(String, u64, u64, i64, bool), StoreError> {
        Ok(self.conn.query_row(
            "SELECT boot_uuid, last_uptime_ns, last_monotonic_ns, last_wall_s, reconciliation_pending FROM ledger_state WHERE id = 1",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, i64>(2)? as u64,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)? != 0,
                ))
            },
        )?)
    }

    fn read_gate_readiness(tx: &rusqlite::Transaction<'_>) -> Result<(bool, bool), StoreError> {
        let mut stmt = tx.prepare_cached(
            "SELECT g.gate_id, g.status 
             FROM gate_audit_seq g 
             INNER JOIN (SELECT gate_id, MAX(seq) AS max_seq FROM gate_audit_seq GROUP BY gate_id) m 
             ON g.gate_id = m.gate_id AND g.seq = m.max_seq",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut passed = std::collections::HashSet::new();
        for row in rows {
            let (gid, st) = row?;
            if st == "PASS" {
                passed.insert(gid);
            }
        }
        let g1_g3 = passed.contains("G1") && passed.contains("G2") && passed.contains("G3");
        let all_12 = (1..=12).all(|n| passed.contains(&format!("G{n}")));
        Ok((g1_g3, all_12))
    }

    /// Expose helper for testing explicit Tier/Provenance raw numbers directly against triggers.
    pub fn try_raw_artifact_insert(
        &mut self,
        artifact_id: &str,
        tier: i64,
        prov: i64,
        wall_s: i64,
    ) -> Result<(), rusqlite::Error> {
        self.conn.execute(
            "INSERT INTO artifacts(artifact_id, data_tier, provenance_bits, sink, created_wall_s) VALUES (?1, ?2, ?3, 'LOCAL_M3', ?4)",
            params![artifact_id, tier, prov, wall_s],
        )?;
        Ok(())
    }

    pub fn try_raw_artifact_update(
        &mut self,
        artifact_id: &str,
        tier: i64,
        prov: i64,
    ) -> Result<(), rusqlite::Error> {
        self.conn.execute(
            "UPDATE artifacts SET data_tier = ?1, provenance_bits = ?2 WHERE artifact_id = ?3",
            params![tier, prov, artifact_id],
        )?;
        Ok(())
    }

    /// Seed deterministic aged rows inside one transaction strictly for `ultra-bench` (M5).
    pub fn seed_aged_bench_data(&mut self, base_wall_s: i64) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for i in 0..10_000i64 {
            tx.execute(
                "INSERT INTO audit_events(wall_s, severity, summary) VALUES (?1, 'INFO', ?2)",
                params![base_wall_s + i, format!("Aged event #{i}")],
            )?;
        }
        for i in 0..1_000i64 {
            let gid = format!("G{}", (i % 12) + 1);
            tx.execute(
                "INSERT INTO gate_audit_seq(gate_id, status, tail_s_unlocked, evidence_summary, detail, verified_wall_s)
                 VALUES (?1, 'PASS', 960, 'verified', 'aged gate row', ?2)",
                params![gid, base_wall_s + i],
            )?;
        }
        for i in 0..200i64 {
            tx.execute(
                "INSERT INTO bench_receipts(receipt_id, model_rev, experiment, kl_divergence, ppl_delta_pct, delta_nll, tier4_passed, tier4_total, created_wall_s)
                 VALUES (?1, 'rev1', 'exp', 0.001, 0.1, 0.01, 22, 22, ?2)",
                params![format!("rec-{i}"), base_wall_s + i],
            )?;
        }
        for i in 0..500i64 {
            tx.execute(
                "INSERT INTO gcp_spend_ledger(idempotency_key, owner_id, project_id, route, reserved_uusd, settled_uusd, state, created_wall_s, settled_wall_s)
                 VALUES (?1, 'TPSExperiments', 'proj', 'batch', 10000, 10000, 'SETTLED', ?2, ?2)",
                params![format!("gcp-aged-{i}"), base_wall_s + i],
            )?;
        }
        tx.execute(
            "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label)
             VALUES ('lease-aged-0', 'k-aged-0', 'TPSExperiments', 'GPU', 'G4', 'ACTIVE', 12880, 3600, 960, 16315, ?1, 'aged')",
            params![base_wall_s],
        )?;
        for i in 0..500i64 {
            tx.execute(
                "INSERT INTO effect_outbox(idempotency_key, lease_id, effect_kind, payload_json, status, attempts, created_wall_s, updated_wall_s)
                 VALUES (?1, 'lease-aged-0', 'START_RUNTIME', '{}', 'ACKED', 1, ?2, ?2)",
                params![format!("ob-aged-{i}"), base_wall_s + i],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Seed synthetic `taint` helper without failing on valid states.
    pub fn validate_label_against_sql(
        &mut self,
        tier: DataTier,
        prov: Provenance,
    ) -> Result<(), StoreError> {
        let label = TaintLabel::new(tier, prov);
        label
            .validate()
            .map_err(|e| StoreError::Domain(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pass_all_12_gates(w: &mut LedgerWriter, wall_s: i64) {
        for n in 1..=12 {
            w.record_gate(
                &format!("G{n}"),
                GateStatus::Pass,
                if n <= 3 { Some(960) } else { None },
                "verified",
                "test pass",
                wall_s,
            )
            .unwrap();
        }
    }

    #[test]
    fn stale_or_empty_confirmation_cannot_expand_to_all_leases() {
        let mut w = LedgerWriter::open_in_memory(1_796_000_000).unwrap();
        w.raw_connection().execute_batch(
            "INSERT INTO leases(lease_id,idempotency_key,owner_id,lane,accelerator,state,
             rate_max_mcu_h,ttl_s,tail_s,reserved_mcu,created_wall_s,job_label) VALUES
             ('gpu','x','TPSExperiments','GPU','G4','RESERVED',12880,3600,960,16315,1796000000,'first'),
             ('tpu','y','TPSExperiments','TPU','TPU v5e-1','RESERVED',3554,3600,960,4502,1796000000,'second')"
        ).unwrap();
        for ids in [
            vec![],
            vec!["gpu".into()],
            vec!["gpu".into(), "gpu".into()],
            vec!["old".into(), "tpu".into()],
        ] {
            assert!(
                w.stop_targets("wrong", &ids, "test", 1_796_000_001)
                    .is_err()
            );
        }
        for query in [
            "SELECT count(*) FROM effect_outbox",
            "SELECT count(*) FROM leases WHERE state != 'RESERVED'",
        ] {
            assert_eq!(
                w.raw_connection()
                    .query_row(query, [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
        let (_, ids, outbox) = w
            .stop_targets(
                "right",
                &["tpu".into(), "gpu".into()],
                "test",
                1_796_000_002,
            )
            .unwrap();
        assert_eq!(ids, ["gpu", "tpu"]);
        assert_eq!(outbox.len(), 2);
    }

    #[test]
    fn ddl_core_invariants_and_no_delete_replace_guards() {
        let mut w = LedgerWriter::open_in_memory(1_796_000_000).unwrap();
        assert_eq!(w.schema_version(), 3);
        pass_all_12_gates(&mut w, 1_796_000_000);

        // 1. P0-1 exact SQLite ceiling CHECK rejects 19,323 for (12880, 1, 5400)
        let under = w.raw_connection().execute(
            "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label) 
             VALUES ('l-bad-ceil','k-bad-ceil','TPSExperiments','GPU','G4','RESERVED',12880,1,5400,19323,1796000000,'bad')",
            [],
        );
        assert!(
            under.is_err(),
            "SQLite CHECK MUST reject truncated ceiling 19323"
        );

        // 2. Exact 19,324 passes CHECK
        w.raw_connection()
            .execute(
                "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label) 
                 VALUES ('l-ok-ceil','k-ok-ceil','TPSExperiments','GPU','G4','RESERVED',12880,1,5400,19324,1796000000,'ok')",
                [],
            )
            .unwrap();

        // 3. Unique partial index leases_one_active_per_lane blocks second GPU lease
        let dup_gpu = w.raw_connection().execute(
            "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label) 
             VALUES ('l-gpu-2','k-gpu-2','TPSExperiments','GPU','L4','RESERVED',2588,600,960,1122,1796000000,'dup')",
            [],
        );
        assert!(
            dup_gpu.is_err(),
            "leases_one_active_per_lane must block second active GPU"
        );

        // 4. Combined rate trigger blocks G4 (12880) + TPU v6e-1 (7004) = 19884 > 18000
        let over_rate = w.raw_connection().execute(
            "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label) 
             VALUES ('l-tpu-v6e','k-tpu-v6e','TPSExperiments','TPU','TPU v6e-1','RESERVED',7004,600,960,3036,1796000000,'burst')",
            [],
        );
        assert!(
            over_rate.is_err(),
            "combined rate trigger must block 19884 > 18000"
        );

        // 5. INSERT OR REPLACE blocked by BEFORE DELETE trigger on leases
        let replace_attempt = w.raw_connection().execute(
            "INSERT OR REPLACE INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label) 
             VALUES ('l-ok-ceil','k-ok-ceil','TPSExperiments','GPU','G4','RELEASED',12880,1,5400,19324,1796000000,'hijack')",
            [],
        );
        assert!(
            replace_attempt.is_err(),
            "INSERT OR REPLACE on leases must be blocked"
        );

        // 6. cs_monotone blocks jumping RESERVED -> RELEASED directly
        let bad_jump = w.raw_connection().execute(
            "UPDATE leases SET state = 'RELEASED', release_confirmed_wall_s = 1796000010, settled_wall_s = 1796002000 WHERE lease_id = 'l-ok-ceil'",
            [],
        );
        assert!(
            bad_jump.is_err(),
            "cs_monotone must reject RESERVED -> RELEASED"
        );

        // 7. Immutable audit_events rejects UPDATE and DELETE
        assert!(
            w.raw_connection()
                .execute("UPDATE audit_events SET summary = 'tampered'", [])
                .is_err()
        );
        assert!(
            w.raw_connection()
                .execute("DELETE FROM audit_events", [])
                .is_err()
        );

        // 8. bench_receipts generated verdict matches Exp 12 FAIL and Turbo v3 PASS
        let exp12 = BenchReceipt {
            receipt_id: "r-exp12".into(),
            model_rev: "c9d02830".into(),
            experiment: "NVFP4 L20-23".into(),
            kl_divergence: 0.0021,
            ppl_delta_pct: 0.532,
            delta_nll: 0.03,
            tier4_passed: 21,
            tier4_total: 22,
        };
        assert_eq!(
            w.record_bench_receipt(&exp12, 1_796_000_005).unwrap(),
            "FAIL"
        );

        let ok = BenchReceipt {
            receipt_id: "r-v3".into(),
            model_rev: "fcc1d88".into(),
            experiment: "Turbo v3".into(),
            kl_divergence: 0.0012,
            ppl_delta_pct: 0.14,
            delta_nll: 0.01,
            tier4_passed: 22,
            tier4_total: 22,
        };
        assert_eq!(w.record_bench_receipt(&ok, 1_796_000_006).unwrap(), "PASS");

        // 9. GCP ceiling trigger enforces $36.00 (36,000,000 uUSD)
        w.reserve_gcp_spend(
            "g1",
            "mag-collector",
            "p1",
            "batch",
            MicroUsd(36_000_000),
            1_796_000_010,
        )
        .unwrap();
        assert!(
            w.reserve_gcp_spend("g2", "spice-pdf", "p2", "batch", MicroUsd(1), 1_796_000_011)
                .is_err()
        );
    }

    #[test]
    fn exhaustive_9216_rust_vs_sqlite_taint_parity_and_descendant_guard() {
        let mut w = LedgerWriter::open_in_memory(1_796_000_000).unwrap();
        let states = TaintLabel::all_raw_states();
        assert_eq!(states.len(), 96);

        // Verify all 9,216 transitions (96 x 96) agree 100% between Rust and SQLite triggers!
        let mut checked = 0usize;
        for (i, &from) in states.iter().enumerate() {
            let aid = format!("a-{i}");
            let rust_valid_from = from.validate().is_ok();
            let sql_insert = w.try_raw_artifact_insert(
                &aid,
                from.tier.rank(),
                from.provenance.bits_i64(),
                1_796_000_000,
            );
            assert_eq!(
                sql_insert.is_ok(),
                rust_valid_from,
                "insert mismatch for {from:?}"
            );

            for &to in &states {
                checked += 1;
                if !rust_valid_from {
                    assert!(TaintLabel::validate_transition(from, to).is_err());
                    continue;
                }
                let rust_ok = TaintLabel::validate_transition(from, to).is_ok();
                // Use a savepoint so each transition starts cleanly from `from`.
                w.raw_connection()
                    .execute_batch("SAVEPOINT sp_taint;")
                    .unwrap();
                let sql_ok = w
                    .try_raw_artifact_update(&aid, to.tier.rank(), to.provenance.bits_i64())
                    .is_ok();
                w.raw_connection()
                    .execute_batch("ROLLBACK TO sp_taint; RELEASE sp_taint;")
                    .unwrap();
                assert_eq!(
                    sql_ok, rust_ok,
                    "Rust vs SQLite mismatch on art_no_launder: {from:?} -> {to:?}"
                );
            }
        }
        assert_eq!(checked, 9_216);

        // P0/2.7 critical missing case: parent reclassification leaving under-classified child MUST fail!
        w.insert_artifact(
            "parent-clean",
            TaintLabel::new(DataTier::T2Public, Provenance::NONE),
            "COLAB",
            1_796_000_001,
        )
        .unwrap();
        w.insert_artifact(
            "child-clean",
            TaintLabel::new(DataTier::T2Public, Provenance::INKLING),
            "OPEN_WEIGHTS",
            1_796_000_002,
        )
        .unwrap();
        w.add_lineage("parent-clean", "child-clean", 1_796_000_003)
            .unwrap();

        // Attempting to taint parent with GOOGLE_AI while child lacks GOOGLE_AI MUST be blocked!
        let reclassify = w.update_artifact_label(
            "parent-clean",
            TaintLabel::new(DataTier::T2Public, Provenance::GOOGLE_AI),
        );
        assert!(
            reclassify.is_err(),
            "art_no_launder MUST reject parent reclassification that under-classifies an existing child"
        );
    }

    #[test]
    fn live_telemetry_cache_flow_and_gcp_settled_writers_roundtrip() {
        let mut w = LedgerWriter::open_in_memory(1_796_000_000).unwrap();
        let agy_view = ultra_contract::AgyQuotaView {
            observed_wall_s: Some(1_796_000_010),
            cli_version: "1.5.30".into(),
            ok: true,
            summary_label: "Gemini 93% 5h · 87% 7d | 3P 100%".into(),
            buckets: vec![ultra_contract::AgyQuotaBucketView {
                id: "gemini-5h".into(),
                group: "Gemini Models".into(),
                window: "5h".into(),
                remaining_pct: 93,
                reset_iso: Some("2026-12-13T13:37:58Z".into()),
            }],
            error: None,
        };
        let payload = serde_json::to_string(&agy_view).unwrap();
        w.upsert_telemetry_cache(
            "agy_quota",
            1_796_000_010,
            true,
            &payload,
            Some("Live Agy synced"),
        )
        .unwrap();
        w.record_flow_usage("TPSExperiments", 25, 10, 1_796_000_020, "veo clip")
            .unwrap();
        assert!(
            w.record_flow_usage("TPSExperiments", -1, 0, 1_796_000_021, "bad")
                .is_err()
        );
        assert!(
            w.record_flow_usage("nonexistent", 1, 0, 1_796_000_021, "bad")
                .is_err()
        );

        w.record_gcp_spend_settled(
            "gcp-settle-1",
            "TPSExperiments",
            "my-ai-searcher-1681174227601",
            "batch",
            MicroUsd(250_000),
            1_796_000_030,
        )
        .unwrap();

        let snap = crate::snapshot::read_snapshot_from_conn(
            w.raw_connection(),
            1,
            1_796_000_035,
            true,
            ultra_contract::DoctorReport {
                checked_wall_s: 1_796_000_035,
                all_passed: true,
                mac_loopback_ok: true,
                checks: vec![],
            },
            std::time::Instant::now(),
        )
        .unwrap();
        assert_eq!(
            snap.allowances.coding_window_label,
            "Gemini 93% 5h · 87% 7d | 3P 100%"
        );
        assert_eq!(snap.allowances.flow_video_used.0, 25);
        assert_eq!(snap.allowances.flow_music_used.0, 10);
        assert_eq!(snap.allowances.gcp_spent_uusd.0, 250_000);
        assert_eq!(snap.agy_quota.unwrap().buckets[0].remaining_pct, 93);
    }
}
