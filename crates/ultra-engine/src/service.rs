use std::collections::HashMap;
use std::time::Instant;

use thiserror::Error;
use ultra_contract::{
    AccountAgyStatusView, AccountProfileView, CockpitSnapshot, DEFAULT_PROFILE_ID, DoctorReport,
    GateStatus, KillOutcome,
};
use ultra_domain::{
    Accelerator, AdmissionDecision, AdmissionPolicy, BenchReceipt, LeaseState, MicroUsd, MilliCu,
    Seconds,
};
use ultra_store::{
    AgyAttributionOutcome, InMemoryTelemetry, LedgerWriter, OutboxStatus, PendingOutboxItem,
    StoreError,
    snapshot::{read_snapshot_from_conn, read_snapshot_with_in_memory_telemetry},
};
use uuid::Uuid;

use crate::clock::{ClockSample, SleepDetection, detect_sleep_gap};

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("store error: {0}")]
    Store(#[from] StoreError),
}

/// Application engine wrapping the exclusive single-writer ledger and policy parameters.
pub struct CockpitEngine {
    writer: LedgerWriter,
    policy: AdmissionPolicy,
    snapshot_seq: u64,
}

impl CockpitEngine {
    pub fn new(writer: LedgerWriter, policy: AdmissionPolicy) -> Self {
        Self {
            writer,
            policy,
            snapshot_seq: 0,
        }
    }

    pub fn policy(&self) -> &AdmissionPolicy {
        &self.policy
    }

    pub fn schema_version(&self) -> i64 {
        self.writer.schema_version()
    }

    pub fn writer_mut(&mut self) -> &mut LedgerWriter {
        &mut self.writer
    }

    /// Evaluate and atomically admit (or reject) a Colab lease on the default profile (`per`).
    #[allow(clippy::too_many_arguments)]
    pub fn request_lease(
        &mut self,
        idempotency_key: &str,
        owner_id: &str,
        accelerator: Accelerator,
        ttl_s: Seconds,
        tail_s: Option<Seconds>,
        job_label: &str,
        replacing_lease_id: Option<&str>,
        now_wall_s: i64,
    ) -> Result<(Option<String>, AdmissionDecision), EngineError> {
        self.request_lease_for_account(
            DEFAULT_PROFILE_ID,
            idempotency_key,
            owner_id,
            accelerator,
            ttl_s,
            tail_s,
            job_label,
            replacing_lease_id,
            now_wall_s,
        )
    }

    /// Evaluate and atomically admit (or reject) a Colab lease on a specific account profile.
    #[allow(clippy::too_many_arguments)]
    pub fn request_lease_for_account(
        &mut self,
        account_id: &str,
        idempotency_key: &str,
        owner_id: &str,
        accelerator: Accelerator,
        ttl_s: Seconds,
        tail_s: Option<Seconds>,
        job_label: &str,
        replacing_lease_id: Option<&str>,
        now_wall_s: i64,
    ) -> Result<(Option<String>, AdmissionDecision), EngineError> {
        let lease_id = format!("lease-{}", &Uuid::new_v4().to_string()[..8]);
        let res = self.writer.admit_lease_for_account(
            &self.policy,
            account_id,
            idempotency_key,
            &lease_id,
            owner_id,
            accelerator,
            ttl_s,
            tail_s,
            job_label,
            replacing_lease_id,
            now_wall_s,
        )?;
        Ok(res)
    }

    pub fn upsert_account(
        &mut self,
        profile: &AccountProfileView,
        wall_s: i64,
    ) -> Result<AccountProfileView, EngineError> {
        Ok(self.writer.upsert_account(profile, wall_s)?)
    }

    pub fn set_active_agy_account(
        &mut self,
        profile_id: &str,
        wall_s: i64,
    ) -> Result<(), EngineError> {
        Ok(self.writer.set_active_agy_account(profile_id, wall_s)?)
    }

    pub fn upsert_active_agy_quota(
        &mut self,
        observed_wall_s: i64,
        ok: bool,
        payload_json: &str,
    ) -> Result<String, EngineError> {
        Ok(self
            .writer
            .upsert_active_agy_quota(observed_wall_s, ok, payload_json)?)
    }

    pub fn upsert_agy_quota_with_identity(
        &mut self,
        observed_email_hash: Option<&str>,
        observed_wall_s: i64,
        ok: bool,
        payload_json: &str,
    ) -> Result<AgyAttributionOutcome, EngineError> {
        Ok(self.writer.upsert_agy_quota_with_identity(
            observed_email_hash,
            observed_wall_s,
            ok,
            payload_json,
        )?)
    }

    pub fn update_account_email_hash(
        &mut self,
        profile_id: &str,
        email_hash: &str,
    ) -> Result<(), EngineError> {
        Ok(self
            .writer
            .update_account_email_hash(profile_id, email_hash)?)
    }

    pub fn check_agy_account_match(
        &self,
        profile_id: &str,
        observed_email_hash: &str,
    ) -> Result<Result<(), String>, EngineError> {
        Ok(self
            .writer
            .check_agy_account_match(profile_id, observed_email_hash)?)
    }

    pub fn read_account_agy_cache(
        &self,
    ) -> Result<(Option<String>, HashMap<String, AccountAgyStatusView>), EngineError> {
        Ok(self.writer.read_account_agy_cache()?)
    }

    pub fn upsert_account_telemetry(
        &mut self,
        profile_id: &str,
        source_key: &str,
        observed_wall_s: i64,
        ok: bool,
        payload_json: &str,
        audit_note: Option<&str>,
    ) -> Result<(), EngineError> {
        Ok(self.writer.upsert_account_telemetry(
            profile_id,
            source_key,
            observed_wall_s,
            ok,
            payload_json,
            audit_note,
        )?)
    }

    pub fn transition_lease(
        &mut self,
        lease_id: &str,
        next: LeaseState,
        wall_s: i64,
        note: &str,
    ) -> Result<(), EngineError> {
        self.writer.transition_lease(lease_id, next, wall_s, note)?;
        Ok(())
    }

    pub fn request_stop(
        &mut self,
        idempotency_key: &str,
        lease_id: Option<&str>,
        reason: &str,
        wall_s: i64,
    ) -> Result<(KillOutcome, Vec<String>, Vec<i64>), EngineError> {
        Ok(self
            .writer
            .request_stop(idempotency_key, lease_id, reason, wall_s)?)
    }

    /// Provider confirms VM teardown (`unassign()` complete).
    /// Transitions `STOP_REQUESTED`/`UNKNOWN`/`ACTIVE` -> `RELEASE_CONFIRMED` -> `SETTLING`
    /// and starts the 1,200 s settlement cooldown timer.
    pub fn confirm_release(
        &mut self,
        lease_id: &str,
        confirmed_wall_s: i64,
    ) -> Result<(), EngineError> {
        self.writer.transition_lease(
            lease_id,
            LeaseState::ReleaseConfirmed,
            confirmed_wall_s,
            "Provider confirmed unassign() teardown",
        )?;
        self.writer.transition_lease(
            lease_id,
            LeaseState::Settling,
            confirmed_wall_s,
            "1,200 s settlement cooldown started",
        )?;
        Ok(())
    }

    /// Finalize settlement after `confirmed_wall_s + 1,200 s` AND fresh post-release balance observation.
    pub fn finalize_settlement(
        &mut self,
        lease_id: &str,
        settled_wall_s: i64,
    ) -> Result<(), EngineError> {
        self.writer.transition_lease(
            lease_id,
            LeaseState::Released,
            settled_wall_s,
            "Post-cooldown balance verified; reservation released",
        )?;
        Ok(())
    }

    /// Dual-clock reaper tick: checks `CLOCK_UPTIME_RAW` vs `CLOCK_MONOTONIC_RAW` + boot UUID.
    /// If a sleep gap (> 5 s) or reboot occurred, holds admission and marks active leases `UNKNOWN`
    /// with durable `RECONCILE_RUNTIME` outbox entries.
    pub fn reaper_clock_tick(
        &mut self,
        now: &ClockSample,
        tolerance_s: u64,
    ) -> Result<(SleepDetection, Vec<String>), EngineError> {
        let (boot_uuid, last_up, last_mono, last_wall, _recon) = self.writer.read_clock_state()?;
        let prev = if boot_uuid.is_empty() && last_up == 0 && last_mono == 0 {
            None
        } else {
            Some(ClockSample {
                boot_uuid: std::borrow::Cow::Owned(boot_uuid),
                uptime_ns: last_up,
                monotonic_ns: last_mono,
                wall_s: last_wall,
            })
        };
        let det = detect_sleep_gap(prev.as_ref(), now, tolerance_s);
        match det {
            SleepDetection::FirstSample | SleepDetection::Normal { .. } => {
                self.writer.update_clock_sample(
                    &now.boot_uuid,
                    now.uptime_ns,
                    now.monotonic_ns,
                    now.wall_s,
                )?;
                Ok((det, vec![]))
            }
            SleepDetection::SleepGapDetected { sleep_gap_s } => {
                let affected = self.writer.record_sleep_or_reboot_interruption(
                    &now.boot_uuid,
                    now.uptime_ns,
                    now.monotonic_ns,
                    now.wall_s,
                    sleep_gap_s,
                    false,
                )?;
                Ok((det, affected))
            }
            SleepDetection::RebootDetected => {
                let affected = self.writer.record_sleep_or_reboot_interruption(
                    &now.boot_uuid,
                    now.uptime_ns,
                    now.monotonic_ns,
                    now.wall_s,
                    0,
                    true,
                )?;
                Ok((det, affected))
            }
        }
    }

    pub fn clear_reconciliation(&mut self, wall_s: i64, note: &str) -> Result<(), EngineError> {
        self.writer.clear_reconciliation_flag(wall_s, note)?;
        Ok(())
    }

    pub fn record_balance_refresh(
        &mut self,
        balance_mcu: MilliCu,
        observed_wall_s: i64,
        oldest_tranche_age_days: u16,
    ) -> Result<(), EngineError> {
        self.record_balance_refresh_for_account(
            DEFAULT_PROFILE_ID,
            balance_mcu,
            observed_wall_s,
            oldest_tranche_age_days,
        )
    }

    pub fn record_balance_refresh_for_account(
        &mut self,
        account_id: &str,
        balance_mcu: MilliCu,
        observed_wall_s: i64,
        oldest_tranche_age_days: u16,
    ) -> Result<(), EngineError> {
        self.writer.record_balance_refresh_for_account(
            account_id,
            balance_mcu,
            observed_wall_s,
            oldest_tranche_age_days,
        )?;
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
    ) -> Result<i64, EngineError> {
        Ok(self.writer.record_gate(
            gate_id,
            status,
            tail_s_unlocked,
            evidence_summary,
            detail,
            verified_wall_s,
        )?)
    }

    pub fn record_bench_receipt(
        &mut self,
        receipt: &BenchReceipt,
        wall_s: i64,
    ) -> Result<String, EngineError> {
        Ok(self.writer.record_bench_receipt(receipt, wall_s)?)
    }

    pub fn record_flow_usage(
        &mut self,
        owner_id: &str,
        video_delta: i64,
        music_delta: i64,
        wall_s: i64,
        note: &str,
    ) -> Result<(), EngineError> {
        Ok(self
            .writer
            .record_flow_usage(owner_id, video_delta, music_delta, wall_s, note)?)
    }

    pub fn record_gcp_spend_settled(
        &mut self,
        idempotency_key: &str,
        owner_id: &str,
        project_id: &str,
        route: &str,
        cost_uusd: MicroUsd,
        wall_s: i64,
    ) -> Result<i64, EngineError> {
        self.record_gcp_spend_settled_for_account(
            DEFAULT_PROFILE_ID,
            idempotency_key,
            owner_id,
            project_id,
            route,
            cost_uusd,
            wall_s,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_gcp_spend_settled_for_account(
        &mut self,
        account_id: &str,
        idempotency_key: &str,
        owner_id: &str,
        project_id: &str,
        route: &str,
        cost_uusd: MicroUsd,
        wall_s: i64,
    ) -> Result<i64, EngineError> {
        Ok(self.writer.record_gcp_spend_settled_for_account(
            account_id,
            idempotency_key,
            owner_id,
            project_id,
            route,
            cost_uusd,
            wall_s,
        )?)
    }

    pub fn upsert_telemetry_cache(
        &mut self,
        source_key: &str,
        observed_wall_s: i64,
        ok: bool,
        payload_json: &str,
        audit_note: Option<&str>,
    ) -> Result<(), EngineError> {
        Ok(self.writer.upsert_telemetry_cache(
            source_key,
            observed_wall_s,
            ok,
            payload_json,
            audit_note,
        )?)
    }

    pub fn pending_outbox_items(
        &self,
        limit: usize,
    ) -> Result<Vec<PendingOutboxItem>, EngineError> {
        Ok(self.writer.pending_outbox_items(limit)?)
    }

    pub fn set_outbox_status(
        &mut self,
        outbox_id: i64,
        status: OutboxStatus,
        wall_s: i64,
    ) -> Result<(), EngineError> {
        Ok(self.writer.set_outbox_status(outbox_id, status, wall_s)?)
    }

    pub fn settling_leases(&self) -> Result<Vec<(String, i64)>, EngineError> {
        Ok(self.writer.settling_leases()?)
    }

    pub fn auto_finalize_settled_leases(
        &mut self,
        now_wall_s: i64,
    ) -> Result<Vec<String>, EngineError> {
        Ok(self
            .writer
            .auto_finalize_settled_leases(now_wall_s, self.policy.settle_cooldown_s.0)?)
    }

    pub fn upsert_telemetry_batch(
        &mut self,
        items: &[(&str, i64, bool, &str, Option<&str>)],
    ) -> Result<(), EngineError> {
        Ok(self.writer.upsert_telemetry_batch(items)?)
    }

    pub fn capture_snapshot(
        &mut self,
        now_wall_s: i64,
        daemon_connected: bool,
        doctor: DoctorReport,
    ) -> Result<CockpitSnapshot, EngineError> {
        self.snapshot_seq = self.snapshot_seq.saturating_add(1);
        Ok(read_snapshot_from_conn(
            self.writer.raw_connection(),
            self.snapshot_seq,
            now_wall_s,
            daemon_connected,
            doctor,
            Instant::now(),
        )?)
    }

    pub fn capture_snapshot_with_telemetry(
        &mut self,
        now_wall_s: i64,
        daemon_connected: bool,
        doctor: DoctorReport,
        telemetry: &InMemoryTelemetry,
    ) -> Result<CockpitSnapshot, EngineError> {
        self.snapshot_seq = self.snapshot_seq.saturating_add(1);
        Ok(read_snapshot_with_in_memory_telemetry(
            self.writer.raw_connection(),
            self.snapshot_seq,
            now_wall_s,
            daemon_connected,
            doctor,
            Instant::now(),
            Some(telemetry),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ultra_domain::AdmissionBlockReason;

    fn seed_all_gates(eng: &mut CockpitEngine, t0: i64) {
        for n in 1..=12 {
            eng.record_gate(
                &format!("G{n}"),
                GateStatus::Pass,
                if n <= 3 { Some(960) } else { None },
                "verified",
                "offline test",
                t0,
            )
            .unwrap();
        }
    }

    #[test]
    fn distinguish_a_recorded_balance_from_the_same_initial_grant() {
        let t0 = 1_796_000_000i64;
        let writer = LedgerWriter::open_in_memory(t0).unwrap();
        let mut eng = CockpitEngine::new(writer, AdmissionPolicy::default());
        let doctor = DoctorReport {
            checked_wall_s: t0,
            all_passed: true,
            mac_loopback_ok: true,
            checks: vec![],
        };
        let before = eng.capture_snapshot(t0, true, doctor.clone()).unwrap();
        assert!(!before.allowances.colab_balance_recorded);
        eng.writer_mut()
            .record_manual_balance(MilliCu::MONTHLY_GRANT, t0)
            .unwrap();
        seed_all_gates(&mut eng, t0);
        let after = eng.capture_snapshot(t0, true, doctor).unwrap();
        assert!(!after.allowances.colab_balance_recorded);
        assert_eq!(after.allowances.colab_available_mcu, MilliCu::ZERO);
        let monitor = after.colab_api.unwrap().monitor.unwrap();
        assert_eq!(monitor.manual.unwrap().balance_mcu, MilliCu::MONTHLY_GRANT);
        assert!(monitor.history.is_empty());
    }

    /// Astra 6.3 First Acceptance Demonstration:
    /// 1) Reject an unsafe lease (G4 + TPU v6e-1 = 19,884 > 18,000, AND A100 failover + TPU v5e-1 = 18,711 > 18,000).
    /// 2) Recover cleanly from an interrupted shutdown across a simulated macOS sleep gap,
    ///    holding new admission until reconciliation, provider release confirmation, 1,200 s cooldown,
    ///    and post-cooldown balance refresh all complete.
    #[test]
    fn first_acceptance_demo_rejected_unsafe_lease_and_recovered_interrupted_shutdown() {
        let t0 = 1_796_000_000i64;
        let writer = LedgerWriter::open_in_memory(t0).unwrap();
        let mut eng = CockpitEngine::new(writer, AdmissionPolicy::default());
        seed_all_gates(&mut eng, t0);
        eng.record_balance_refresh(MilliCu(750_000), t0, 30)
            .unwrap();

        // Admit safe G4 lease
        let (gpu_id, dec1) = eng
            .request_lease(
                "idem-1",
                "TPSExperiments",
                Accelerator::G4Blackwell,
                Seconds(2_100),
                None,
                "DSpark D1-D8 judge",
                None,
                t0 + 1,
            )
            .unwrap();
        assert!(dec1.allowed);
        let gpu_id = gpu_id.unwrap();
        eng.transition_lease(&gpu_id, LeaseState::Starting, t0 + 2, "starting")
            .unwrap();
        eng.transition_lease(&gpu_id, LeaseState::Active, t0 + 10, "active")
            .unwrap();

        // 1. Unsafe concurrent TPU v6e-1 (12880 + 7004 = 19884 > 18000) MUST be rejected!
        let (bad_id, bad_dec) = eng
            .request_lease(
                "idem-unsafe-burst",
                "TPSExperiments",
                Accelerator::TpuV6e1,
                Seconds(1_800),
                None,
                "Gemma burst",
                None,
                t0 + 15,
            )
            .unwrap();
        assert!(bad_id.is_none());
        assert!(!bad_dec.allowed);
        assert!(
            bad_dec
                .reasons
                .contains(&AdmissionBlockReason::CombinedRateExceeded {
                    combined_mcu_h: MilliCu(19_884),
                    cap_mcu_h: MilliCu(18_000),
                })
        );

        // Establish initial clock sample before sleep
        let c0 = ClockSample {
            boot_uuid: "mac-boot-1".into(),
            uptime_ns: 1_000_000_000_000,
            monotonic_ns: 1_000_000_000_000,
            wall_s: t0 + 20,
        };
        assert_eq!(
            eng.reaper_clock_tick(&c0, 5).unwrap().0,
            SleepDetection::FirstSample
        );

        // Operator requests stop, then Mac goes to sleep before provider confirms!
        let (outcome, stopped, outbox_ids) = eng
            .request_stop("kill-1", Some(&gpu_id), "operator stop", t0 + 30)
            .unwrap();
        assert_eq!(outcome, KillOutcome::StopRequested);
        assert_eq!(stopped, vec![gpu_id.clone()]);
        assert_eq!(outbox_ids.len(), 1);

        // Simulated 600-second macOS sleep gap: awake +10s, continuous monotonic +610s
        let c1 = ClockSample {
            boot_uuid: "mac-boot-1".into(),
            uptime_ns: 1_010_000_000_000,
            monotonic_ns: 1_610_000_000_000,
            wall_s: t0 + 630,
        };
        let (det, affected) = eng.reaper_clock_tick(&c1, 5).unwrap();
        assert_eq!(det, SleepDetection::SleepGapDetected { sleep_gap_s: 600 });
        assert_eq!(affected, vec![gpu_id.clone()]);

        // Admission MUST stay blocked during reconciliation even for a tiny L4 lease!
        let (_, blocked_recon) = eng
            .request_lease(
                "idem-during-recon",
                "t3code-voice",
                Accelerator::L4Ada,
                Seconds(600),
                None,
                "blocked during recon",
                None,
                t0 + 635,
            )
            .unwrap();
        assert!(!blocked_recon.allowed);
        assert!(
            blocked_recon
                .reasons
                .contains(&AdmissionBlockReason::ReconciliationPending)
        );

        // Reconciliation confirms provider release at t0 + 640 -> starts 1,200 s cooldown (ready at t0 + 1840)
        eng.confirm_release(&gpu_id, t0 + 640).unwrap();
        eng.clear_reconciliation(t0 + 641, "Provider confirmed teardown after wake")
            .unwrap();

        // Attempting finalize_settlement before balance refresh >= t0 + 1840 MUST fail!
        assert!(eng.finalize_settlement(&gpu_id, t0 + 1_000).is_err());

        // At t0 + 1,850, refresh Colab balance and finalize settlement -> lease cleanly RELEASED!
        eng.record_balance_refresh(MilliCu(744_000), t0 + 1_850, 30)
            .unwrap();
        eng.finalize_settlement(&gpu_id, t0 + 1_851).unwrap();

        // Now a fresh safe G4 lease admits cleanly!
        let (ok_id, ok_dec) = eng
            .request_lease(
                "idem-after-recovery",
                "TPSExperiments",
                Accelerator::G4Blackwell,
                Seconds(1_800),
                None,
                "post-recovery clean run",
                None,
                t0 + 1_860,
            )
            .unwrap();
        assert!(
            ok_dec.allowed,
            "expected clean admission after settlement, got {:?}",
            ok_dec.reasons
        );
        assert!(ok_id.is_some());
    }
}
