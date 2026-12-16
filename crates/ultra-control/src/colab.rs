//! Settlement of released leases, and the offline provider simulation of Release 1.
//!
//! [`settlement_step`] settles the v4 leases of the ledger from verified account readings. The
//! `AsyncColabProvider` workers below it run only against in-memory ledgers.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::watch;
use tracing::{info, warn};
use ultra_contract::CockpitSnapshot;
use ultra_store::OutboxStatus;

use ultra_contract::GateStatus;
use ultra_domain::{LeaseBurnEstimate, LeaseState, MilliCu, WorkloadProfile};
use ultra_store::{RuntimeLeaseRecord, SettlementWindow, TrustedGateSource};

use crate::collectors::ColabUsageReading;
use crate::orchestrator::{
    Burn, CALIBRATION_SAMPLE_S, Evidence, G1_VALID_S, is_managed, observe_profile,
    record_burn_sample, record_gate,
};
use crate::runtime::DaemonHandle;

/// Shortest time between two account reads that a waiting settlement asks for.
const SETTLEMENT_READ_SPACING_S: i64 = 20;
const SETTLEMENT_INTERVAL: Duration = Duration::from_secs(20);

/// The part of the account balance that a lease can explain: its planned rate over the time from
/// its creation to the confirmed release, rounded up.
fn estimate(lease: &RuntimeLeaseRecord) -> (i64, MilliCu) {
    let duration = lease
        .release_confirmed_wall_s
        .map_or(0, |released| (released - lease.created_wall_s).max(0));
    // A refused create made nothing, so it used nothing.
    let refused = lease
        .create
        .as_ref()
        .is_some_and(|create| create.definite_non_creating_refusal);
    let burn = if refused {
        0
    } else {
        let product = i128::from(lease.rate_max_mcu_h.0) * i128::from(duration);
        i64::try_from((product + 3_599) / 3_600).unwrap_or(i64::MAX)
    };
    (duration, MilliCu(burn))
}

/// Released leases of one Google account whose windows touch. One balance change covers them, so
/// they settle together.
fn clusters<'a>(
    settling: &[&'a RuntimeLeaseRecord],
    cooldown_s: i64,
) -> Vec<Vec<&'a RuntimeLeaseRecord>> {
    let mut ordered = settling.to_vec();
    ordered.sort_by_key(|l| (l.verified_subject_id.clone(), l.created_wall_s));
    let mut out: Vec<Vec<&RuntimeLeaseRecord>> = Vec::new();
    let mut end = i64::MIN;
    for lease in ordered {
        let lease_end = lease
            .release_confirmed_wall_s
            .map_or(i64::MAX, |at| at.saturating_add(cooldown_s));
        match out.last_mut() {
            Some(cluster)
                if cluster[0].verified_subject_id == lease.verified_subject_id
                    && lease.created_wall_s <= end =>
            {
                cluster.push(lease);
                end = end.max(lease_end);
            }
            _ => {
                out.push(vec![lease]);
                end = lease_end;
            }
        }
    }
    out
}

/// Settles released v4 leases once their cooldown ended and a later verified reading exists.
#[derive(Default)]
pub struct SettlementWatcher {
    read_at: HashMap<String, i64>,
}

impl SettlementWatcher {
    /// Settle what is ready. Returns the released lease IDs.
    pub async fn step(&mut self, daemon: &DaemonHandle) -> Vec<String> {
        let Ok(leases) = daemon.ledger_read(|writer| writer.runtime_leases()).await else {
            return Vec::new();
        };
        let cooldown = i64::try_from(daemon.cooldown_s()).unwrap_or(i64::MAX);
        let settling: Vec<&RuntimeLeaseRecord> = leases
            .iter()
            .filter(|l| {
                is_managed(l)
                    && l.state == LeaseState::Settling
                    && l.verified_subject_id.is_some()
                    && l.release_confirmed_wall_s.is_some()
            })
            .collect();
        let mut released = Vec::new();
        for cluster in clusters(&settling, cooldown) {
            let end = cluster
                .iter()
                .filter_map(|l| l.release_confirmed_wall_s)
                .max()
                .unwrap_or(i64::MAX)
                .saturating_add(cooldown);
            // A lease that still runs shares the balance change, so wait for it.
            let blocked = leases.iter().any(|other| {
                other.state != LeaseState::Settling
                    && other.verified_subject_id == cluster[0].verified_subject_id
                    && other.created_wall_s <= end
            });
            if blocked {
                continue;
            }
            if let Some(ids) = self.settle(daemon, &cluster, end).await {
                released.extend(ids);
            }
        }
        released
    }

    async fn settle(
        &mut self,
        daemon: &DaemonHandle,
        cluster: &[&RuntimeLeaseRecord],
        ready_at: i64,
    ) -> Option<Vec<String>> {
        let now = daemon.now().wall_s;
        if now < ready_at {
            return None;
        }
        let first = cluster.iter().min_by_key(|l| l.created_wall_s)?;
        let subject = first.verified_subject_id.clone()?;
        let (profile, subject_key) = (first.profile_id.clone(), subject.clone());
        let started = first.created_wall_s;
        let readings = daemon
            .ledger_read(move |writer| writer.verified_readings(&profile, &subject_key, 0, now))
            .await
            .ok()?;
        // The balance must be read after the cooldown, not before it.
        let Some(after) = readings.iter().rev().find(|r| r.checked_wall_s >= ready_at) else {
            let read_at = self.read_at.get(&first.profile_id).copied();
            if daemon.provider().is_some()
                && read_at.is_none_or(|at| now - at >= SETTLEMENT_READ_SPACING_S)
            {
                self.read_at.insert(first.profile_id.clone(), now);
                if let Err(error) = observe_profile(daemon, &first.profile_id).await {
                    warn!(%error, "post-cooldown balance read failed");
                }
            }
            return None;
        };
        // Without an earlier reading, or after a deposit, nothing is proven: hold the estimate.
        let delta = readings
            .iter()
            .rev()
            .find(|r| r.checked_wall_s <= started)
            .map_or(0, |before| {
                (before.balance_mcu.0 - after.balance_mcu.0).max(0)
            });

        let mut ids = Vec::new();
        let mut estimates = Vec::new();
        let mut duration_total = 0_i64;
        for lease in cluster {
            let (duration, burn) = estimate(lease);
            duration_total += duration;
            ids.push(lease.lease_id.clone());
            estimates.push(LeaseBurnEstimate {
                lease_id: lease.lease_id.clone(),
                estimated_burn: burn,
            });
        }
        ids.sort();
        let window = SettlementWindow {
            idempotency_key: format!("window:{}", ids.join("+")),
            verified_subject_id: subject,
            leases: estimates,
            observed_delta_mcu: delta,
            total_active_duration_s: u64::try_from(duration_total.max(1)).unwrap_or(1),
            wall_s: now,
        };
        let outcome = daemon
            .ledger(move |writer| writer.settle_window_and_release(&window))
            .await
            .inspect_err(|error| warn!(%error, "settlement failed"))
            .ok()?;
        info!(?ids, branch = outcome.branch.as_str(), "leases settled");
        if let [lease] = cluster {
            let burn = Burn {
                duration_s: estimate(lease).0,
                delta_mcu: delta,
                rate_max_mcu_h: readings
                    .iter()
                    .filter(|r| r.checked_wall_s >= started)
                    .map(|r| r.rate_mcu_h)
                    .max()
                    .unwrap_or(MilliCu::ZERO),
                external_activity: readings.iter().any(|r| {
                    r.checked_wall_s >= started
                        && (r.active_assignments > 1
                            || r.runtimes_listed_count.is_some_and(|n| n > 1))
                }),
                balance_increased: false,
            };
            renew_gates(daemon, lease, burn).await;
        }
        Some(ids)
    }
}

/// An isolated run of at least 600 s with a verified balance change proves the teardown (G1) and
/// the burn (G11) again.
async fn renew_gates(daemon: &DaemonHandle, lease: &RuntimeLeaseRecord, burn: Burn) {
    let observed = lease.runtime_id.is_some();
    if !observed
        || burn.duration_s < CALIBRATION_SAMPLE_S
        || burn.delta_mcu <= 0
        || burn.external_activity
    {
        return;
    }
    let calibration = lease.workload == WorkloadProfile::Calibration;
    if calibration {
        // A calibration that stopped on its own sample already recorded both.
        let (profile, subject, hardware) = (
            lease.profile_id.clone(),
            lease.verified_subject_id.clone().unwrap_or_default(),
            lease.hardware_key.clone(),
        );
        let now = daemon.now().wall_s;
        let current = daemon
            .ledger_read(move |writer| {
                writer.is_gate_current_v6(
                    &profile,
                    "G11",
                    &subject,
                    Some(&hardware),
                    None,
                    ultra_store::GATE_POLICY_REV,
                    now,
                )
            })
            .await
            .unwrap_or(false);
        if current {
            return;
        }
    }
    if record_burn_sample(daemon, lease, burn, None)
        .await
        .is_none()
    {
        return;
    }
    record_gate(
        daemon,
        lease,
        Evidence {
            gate_id: "G1",
            status: GateStatus::Pass,
            source: if calibration {
                TrustedGateSource::CalibrationExecutor
            } else {
                TrustedGateSource::DaemonInternal
            },
            image_version: lease.image_version.clone(),
            valid_s: G1_VALID_S,
            summary: "runtime removal confirmed and settled".into(),
        },
    )
    .await;
}

pub async fn run_ledger_settlement_watcher(
    daemon: DaemonHandle,
    mut shutdown: watch::Receiver<bool>,
) {
    let notify = daemon.settlement_notifier();
    let mut watcher = SettlementWatcher::default();
    let mut interval = tokio::time::interval(SETTLEMENT_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = notify.notified() => {}
            _ = interval.tick() => {}
        }
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = watcher.step(&daemon) => {}
        }
    }
    info!("settlement watcher shutting down cleanly");
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderDispatchResult {
    ReleasedConfirmed { wall_s: i64 },
    Dispatched { note: String },
}

pub trait AsyncColabProvider: Send + Sync {
    fn dispatch_effect<'a>(
        &'a self,
        snapshot: &'a CockpitSnapshot,
        lease_id: &'a str,
        effect_kind: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<ProviderDispatchResult, String>> + Send + 'a>>;

    fn probe_usage<'a>(
        &'a self,
        snapshot: &'a CockpitSnapshot,
    ) -> Pin<Box<dyn Future<Output = Result<ColabUsageReading, String>> + Send + 'a>>;
}

fn now_wall_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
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

/// Event-driven outbox dispatch loop woken immediately via `Notify` on stop/admit/reconcile.
pub async fn run_outbox_worker_with_provider(
    daemon: DaemonHandle,
    provider: Arc<dyn AsyncColabProvider>,
    mut shutdown: watch::Receiver<bool>,
) {
    let notify = daemon.outbox_notifier();
    let mut fallback = tokio::time::interval(Duration::from_secs(30));
    fallback.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let _ = fallback.tick().await;

    let mut next_retry_at: HashMap<i64, Instant> = HashMap::new();

    loop {
        let items = daemon.pending_outbox(16).await;
        if !items.is_empty() {
            let snap = daemon.latest_snapshot_arc();
            let now_inst = Instant::now();
            for item in items {
                if item.attempts > 0
                    && next_retry_at
                        .get(&item.outbox_id)
                        .is_some_and(|t| now_inst < *t)
                {
                    continue;
                }
                let outbox_id = item.outbox_id;
                let lease_id = item.lease_id;
                let effect_kind = item.effect_kind;
                match provider
                    .dispatch_effect(&snap, &lease_id, &effect_kind)
                    .await
                {
                    Ok(ProviderDispatchResult::ReleasedConfirmed { wall_s }) => {
                        next_retry_at.remove(&outbox_id);
                        if effect_kind == "RECONCILE_RUNTIME" {
                            // An account count is never evidence about a particular lease.
                            daemon.mark_outbox(outbox_id, OutboxStatus::Failed).await;
                            continue;
                        }
                        daemon.mark_outbox(outbox_id, OutboxStatus::Acked).await;
                        if matches!(effect_kind.as_str(), "UNASSIGN_RUNTIME" | "EMERGENCY_KILL") {
                            let resp = daemon.confirm_release_internal(&lease_id, wall_s).await;
                            if !resp.ok {
                                warn!(%lease_id, ?resp.payload, "confirm_release_internal rejected");
                            }
                        }
                    }
                    Ok(ProviderDispatchResult::Dispatched { note }) => {
                        next_retry_at.remove(&outbox_id);
                        info!(%lease_id, %effect_kind, %note, "dispatched outbox effect");
                        daemon.mark_outbox(outbox_id, OutboxStatus::Dispatched).await;
                    }
                    Err(reason) => {
                        let backoff_s = (1u64 << (item.attempts.clamp(0, 4) as u32)).min(30);
                        next_retry_at
                            .insert(outbox_id, Instant::now() + Duration::from_secs(backoff_s));
                        warn!(outbox_id, %lease_id, %effect_kind, %reason, "outbox dispatch blocked");
                        daemon.mark_outbox(outbox_id, OutboxStatus::Failed).await;
                    }
                }
            }
        }

        tokio::select! {
            _ = wait_shutdown(&mut shutdown) => {
                info!("outbox worker shutting down cleanly");
                return;
            }
            _ = notify.notified() => {}
            _ = fallback.tick() => {}
        }
    }
}

/// Exact-deadline settlement watcher: wakes at `release_confirmed_wall_s + cooldown_s`,
/// captures a post-cooldown balance observation, and transitions `SETTLING -> RELEASED`.
pub async fn run_settlement_watcher_with_provider(
    daemon: DaemonHandle,
    provider: Arc<dyn AsyncColabProvider>,
    mut shutdown: watch::Receiver<bool>,
) {
    let notify = daemon.settlement_notifier();
    let cooldown_s = daemon.cooldown_s() as i64;

    loop {
        let settling = daemon.settling_leases().await;
        let earliest_ready_wall = settling
            .iter()
            .map(|(_, rel_wall)| rel_wall.saturating_add(cooldown_s))
            .min();

        let Some(ready_at_s) = earliest_ready_wall else {
            tokio::select! {
                _ = wait_shutdown(&mut shutdown) => {
                    info!("settlement watcher shutting down cleanly");
                    return;
                }
                _ = notify.notified() => continue,
            }
        };

        let target_sys = UNIX_EPOCH + Duration::from_secs(ready_at_s.max(0) as u64);
        if let Ok(wait_dur) = target_sys.duration_since(SystemTime::now()) {
            let sleep_dur = wait_dur + Duration::from_millis(2);
            tokio::select! {
                _ = wait_shutdown(&mut shutdown) => {
                    info!("settlement watcher shutting down cleanly");
                    return;
                }
                _ = notify.notified() => continue,
                _ = tokio::time::sleep(sleep_dur) => {}
            }
        }

        let now = now_wall_s();
        if now >= ready_at_s {
            let snap = daemon.latest_snapshot_arc();
            let last_bal_wall = snap.captured_wall_s.saturating_sub(snap.ledger_age_s as i64);
            if !snap.allowances.colab_balance_recorded || last_bal_wall < ready_at_s {
                match provider.probe_usage(&snap).await {
                    Ok(reading) => {
                        let obs_wall = now_wall_s().max(ready_at_s);
                        let _ = daemon
                            .record_balance_refresh_internal(reading.balance_mcu, obs_wall, 1)
                            .await;
                    }
                    Err(e) => {
                        warn!(%e, "post-cooldown balance refresh deferred");
                        tokio::select! {
                            _ = wait_shutdown(&mut shutdown) => return,
                            _ = notify.notified() => {}
                            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                        }
                        continue;
                    }
                }
            }
            let finalized = daemon.finalize_ready_settlements().await;
            if !finalized.is_empty() {
                info!(?finalized, "settlement watcher finalized SETTLING -> RELEASED");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ultra_domain::{Accelerator, AdmissionPolicy, LeaseState, MilliCu, Seconds};
    use ultra_engine::CockpitEngine;
    use ultra_store::LedgerWriter;

    struct MockColabProvider {
        balance_mcu: MilliCu,
        active_assignments: u32,
    }

    impl AsyncColabProvider for MockColabProvider {
        fn dispatch_effect<'a>(
            &'a self,
            _snapshot: &'a CockpitSnapshot,
            _lease_id: &'a str,
            _effect_kind: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<ProviderDispatchResult, String>> + Send + 'a>>
        {
            Box::pin(async { Err("No named release evidence".into()) })
        }

        fn probe_usage<'a>(
            &'a self,
            _snapshot: &'a CockpitSnapshot,
        ) -> Pin<Box<dyn Future<Output = Result<ColabUsageReading, String>> + Send + 'a>> {
            let bal = self.balance_mcu;
            let active = self.active_assignments;
            Box::pin(async move {
                Ok(ColabUsageReading {
                    balance_mcu: bal,
                    rate_mcu_h: MilliCu::ZERO,
                    active_assignments: active,
                })
            })
        }
    }

    #[tokio::test]
    async fn settlement_watcher_unlocks_lane_at_exact_cooldown_boundary() {
        let now = now_wall_s();
        let mut w = LedgerWriter::open_in_memory(now - 2_000).unwrap();
        for n in 1..=12 {
            w.record_gate(
                &format!("G{n}"),
                ultra_contract::GateStatus::Pass,
                if n <= 3 { Some(960) } else { None },
                "ok",
                "test",
                now - 2_000,
            )
            .unwrap();
        }
        w.record_balance_refresh(MilliCu(750_000), now - 1_500, 30)
            .unwrap();
        let (lid, _) = w
            .admit_lease(
                &AdmissionPolicy::default(),
                "idem-settle-test",
                "lease-settle-test",
                "TPSExperiments",
                Accelerator::G4Blackwell,
                Seconds(600),
                None,
                "settle test",
                None,
                now - 1_400,
            )
            .unwrap();
        let lid = lid.unwrap();
        w.transition_lease(&lid, LeaseState::Starting, now - 1_350, "start")
            .unwrap();
        w.transition_lease(&lid, LeaseState::Active, now - 1_300, "active")
            .unwrap();

        let daemon =
            DaemonHandle::spawn_simulation(CockpitEngine::new(w, AdmissionPolicy::default()))
                .unwrap();
        let (tx, rx) = watch::channel(false);
        let provider = Arc::new(MockColabProvider {
            balance_mcu: MilliCu(740_000),
            active_assignments: 0,
        });
        let watcher = tokio::spawn(run_settlement_watcher_with_provider(
            daemon.clone(),
            provider,
            rx,
        ));

        // Confirm release at now - 1199 -> ready at now + 1 (real 1,200 s cooldown expires in <= 1 s!).
        let resp = daemon.confirm_release_internal(&lid, now - 1_199).await;
        assert!(resp.ok);

        let mut snap_rx = daemon.subscribe_snapshots();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            if snap_rx.borrow().active_leases.is_empty() {
                break;
            }
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(!rem.is_zero(), "lease did not transition SETTLING -> RELEASED");
            let _ = tokio::time::timeout(rem, snap_rx.changed()).await;
        }
        let _ = tx.send(true);
        let _ = watcher.await;
    }

    #[tokio::test]
    async fn monitor_cannot_release_unknown_leases_on_zero_assignments() {
        let now = now_wall_s();
        let mut w = LedgerWriter::open_in_memory(now - 2_000).unwrap();
        for n in 1..=12 {
            w.record_gate(
                &format!("G{n}"),
                ultra_contract::GateStatus::Pass,
                if n <= 3 { Some(960) } else { None },
                "ok",
                "test",
                now - 2_000,
            )
            .unwrap();
        }
        w.record_balance_refresh(MilliCu(750_000), now - 150, 30)
            .unwrap();
        let (lid, _) = w
            .admit_lease(
                &AdmissionPolicy::default(),
                "idem-recon-test",
                "lease-recon-test",
                "TPSExperiments",
                Accelerator::G4Blackwell,
                Seconds(600),
                None,
                "recon test",
                None,
                now - 100,
            )
            .unwrap();
        let lid = lid.unwrap();
        w.transition_lease(&lid, LeaseState::Starting, now - 90, "start")
            .unwrap();
        w.transition_lease(&lid, LeaseState::Active, now - 80, "active")
            .unwrap();
        w.record_sleep_or_reboot_interruption("boot", 10, 20, now - 5, 600, false)
            .unwrap();

        let daemon =
            DaemonHandle::spawn(CockpitEngine::new(w, AdmissionPolicy::default())).unwrap();
        assert!(daemon.latest_snapshot().reconciliation_pending);

        let before = daemon.latest_snapshot();
        assert!(!before.outbox_pending.is_empty());
        assert!(daemon.pending_outbox(8).await.is_empty());
        assert!(!daemon.confirm_release_internal(&lid, now).await.ok);
        assert!(!daemon.clear_reconciliation_internal("count zero").await.ok);
        daemon.trigger_clock_tick().await.unwrap();
        let after = daemon.latest_snapshot();
        assert!(after.reconciliation_pending);
        assert_eq!(before.active_leases, after.active_leases);
        assert_eq!(before.outbox_pending, after.outbox_pending);
    }
}
