//! Honest Colab provider boundary, event-driven outbox dispatch worker,
//! post-sleep reconciliation, and exact-deadline 1,200 s settlement watcher.
//!
//! Strictly refuses to fabricate teardown confirmations when `colaboratory.googleapis.com`
//! is disabled or when `colab stop` fails/requires OAuth sign-in.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::process::Command;
use tokio::sync::watch;
use tokio::time::timeout;
use tracing::{info, warn};
use ultra_contract::CockpitSnapshot;
use ultra_store::OutboxStatus;

use crate::adc::SingleFlightAdc;
use crate::collectors::{
    COLAB_AUTH_MODE, ColabUsageReading, collect_colab_usage, resolve_colab_bin,
};
use crate::runtime::DaemonHandle;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderDispatchResult {
    ReleasedConfirmed { wall_s: i64 },
    Dispatched { note: String },
}

pub trait ColabProvider: Send + Sync {
    fn dispatch_effect(
        &self,
        snapshot: &CockpitSnapshot,
        lease_id: &str,
        effect_kind: &str,
    ) -> Result<ProviderDispatchResult, String>;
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

pub struct GcpColabProvider {
    _adc: Arc<SingleFlightAdc>,
}

impl Default for GcpColabProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl GcpColabProvider {
    pub fn new() -> Self {
        Self {
            _adc: SingleFlightAdc::new(Duration::from_secs(15)),
        }
    }

    pub async fn dispatch_effect_async(
        &self,
        snapshot: &CockpitSnapshot,
        lease_id: &str,
        effect_kind: &str,
    ) -> Result<ProviderDispatchResult, String> {
        let enabled = snapshot
            .colab_api
            .as_ref()
            .is_some_and(|c| c.colaboratory_enabled);
        if !enabled {
            return Err(format!(
                "colaboratory.googleapis.com disabled on GCP project; cannot auto-execute {effect_kind} for {lease_id}"
            ));
        }

        let Some(colab_bin) = resolve_colab_bin() else {
            return Err(format!(
                "google-colab-cli not installed; cannot auto-execute {effect_kind} for {lease_id}"
            ));
        };

        if effect_kind == "RECONCILE_RUNTIME" {
            let reading = collect_colab_usage(&colab_bin).await?;
            if reading.active_assignments == 0 {
                return Ok(ProviderDispatchResult::ReleasedConfirmed {
                    wall_s: now_wall_s(),
                });
            }
            return Err(format!(
                "runtime still active on Colab (active_assignments={}); operator stop or reconciliation required for {lease_id}",
                reading.active_assignments
            ));
        }

        if !matches!(effect_kind, "UNASSIGN_RUNTIME" | "EMERGENCY_KILL") {
            return Err(format!(
                "effect_kind '{effect_kind}' requires interactive session setup for {lease_id}"
            ));
        }

        let preferred = COLAB_AUTH_MODE.load(Ordering::Relaxed);
        let try_order: [Vec<&str>; 2] = if preferred == 2 {
            [
                vec!["--auth", "adc", "stop", "-s", lease_id],
                vec!["stop", "-s", lease_id],
            ]
        } else {
            [
                vec!["stop", "-s", lease_id],
                vec!["--auth", "adc", "stop", "-s", lease_id],
            ]
        };

        let mut last_err = String::new();
        for auth_args in try_order {
            let mode_val = if auth_args[0] == "--auth" { 2u8 } else { 1u8 };
            let mut cmd = Command::new(&colab_bin);
            cmd.args(&auth_args)
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true);
            match timeout(Duration::from_secs(15), cmd.output()).await {
                Ok(Ok(out)) if out.status.success() => {
                    COLAB_AUTH_MODE.store(mode_val, Ordering::Relaxed);
                    return Ok(ProviderDispatchResult::ReleasedConfirmed {
                        wall_s: now_wall_s(),
                    });
                }
                Ok(Ok(out)) => {
                    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    last_err = format!("colab {} exited {}: {}", auth_args.join(" "), out.status, err);
                }
                Ok(Err(e)) => {
                    return Err(format!("colab stop spawn error for {lease_id}: {e}"));
                }
                Err(_) => {
                    last_err = format!("colab {} timed out after 15s for {lease_id}", auth_args.join(" "));
                }
            }
        }
        Err(if last_err.is_empty() {
            format!("colab stop did not confirm release for {lease_id}")
        } else {
            last_err
        })
    }

    pub async fn probe_usage_async(
        &self,
        snapshot: &CockpitSnapshot,
    ) -> Result<ColabUsageReading, String> {
        let enabled = snapshot
            .colab_api
            .as_ref()
            .is_some_and(|c| c.colaboratory_enabled);
        if !enabled {
            return Err("colaboratory.googleapis.com disabled on GCP project".into());
        }
        let colab_bin =
            resolve_colab_bin().ok_or_else(|| "google-colab-cli not installed".to_string())?;
        collect_colab_usage(&colab_bin).await
    }
}

impl ColabProvider for GcpColabProvider {
    fn dispatch_effect(
        &self,
        snapshot: &CockpitSnapshot,
        lease_id: &str,
        effect_kind: &str,
    ) -> Result<ProviderDispatchResult, String> {
        let enabled = snapshot
            .colab_api
            .as_ref()
            .is_some_and(|c| c.colaboratory_enabled);
        if !enabled {
            return Err(format!(
                "colaboratory.googleapis.com disabled on GCP project; cannot auto-execute {effect_kind} for {lease_id}"
            ));
        }
        Err(format!(
            "use async dispatch_effect_async for {lease_id} ({effect_kind})"
        ))
    }
}

impl AsyncColabProvider for GcpColabProvider {
    fn dispatch_effect<'a>(
        &'a self,
        snapshot: &'a CockpitSnapshot,
        lease_id: &'a str,
        effect_kind: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<ProviderDispatchResult, String>> + Send + 'a>> {
        Box::pin(self.dispatch_effect_async(snapshot, lease_id, effect_kind))
    }

    fn probe_usage<'a>(
        &'a self,
        snapshot: &'a CockpitSnapshot,
    ) -> Pin<Box<dyn Future<Output = Result<ColabUsageReading, String>> + Send + 'a>> {
        Box::pin(self.probe_usage_async(snapshot))
    }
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
pub async fn run_outbox_worker(daemon: DaemonHandle, shutdown: watch::Receiver<bool>) {
    let provider = Arc::new(GcpColabProvider::new());
    run_outbox_worker_with_provider(daemon, provider, shutdown).await;
}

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
                        daemon.mark_outbox(outbox_id, OutboxStatus::Acked).await;
                        if effect_kind == "RECONCILE_RUNTIME" {
                            let _ = daemon
                                .reconcile_zero_active_internal(
                                    "Colab active_assignments=0 verified post-wake",
                                )
                                .await;
                        } else if matches!(effect_kind.as_str(), "UNASSIGN_RUNTIME" | "EMERGENCY_KILL") {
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
pub async fn run_settlement_watcher(daemon: DaemonHandle, shutdown: watch::Receiver<bool>) {
    let provider = Arc::new(GcpColabProvider::new());
    run_settlement_watcher_with_provider(daemon, provider, shutdown).await;
}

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
    use ultra_gates::synthetic_doctor_report;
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
            let active = self.active_assignments;
            Box::pin(async move {
                if active == 0 {
                    Ok(ProviderDispatchResult::ReleasedConfirmed {
                        wall_s: now_wall_s(),
                    })
                } else {
                    Err("runtime active".into())
                }
            })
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
    async fn provider_refuses_when_colab_api_disabled() {
        let w = LedgerWriter::open_in_memory(1_797_000_000).unwrap();
        let mut eng = CockpitEngine::new(w, AdmissionPolicy::default());
        let snap = eng
            .capture_snapshot(
                1_797_000_000,
                true,
                synthetic_doctor_report(1_797_000_000, true),
            )
            .unwrap();
        let provider = GcpColabProvider::new();
        let err = provider
            .dispatch_effect_async(&snap, "lease-test", "UNASSIGN_RUNTIME")
            .await
            .unwrap_err();
        assert!(err.contains("disabled"));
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
            DaemonHandle::spawn(CockpitEngine::new(w, AdmissionPolicy::default())).unwrap();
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
    async fn notify_outbox_dispatches_and_reconciles_sleep_immediately() {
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

        let (tx, rx) = watch::channel(false);
        let provider = Arc::new(MockColabProvider {
            balance_mcu: MilliCu(745_000),
            active_assignments: 0,
        });
        let worker = tokio::spawn(run_outbox_worker_with_provider(
            daemon.clone(),
            provider,
            rx,
        ));
        let mut snap_rx = daemon.subscribe_snapshots();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if !snap_rx.borrow().reconciliation_pending {
                break;
            }
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(!rem.is_zero(), "reconciliation_pending never cleared");
            let _ = tokio::time::timeout(rem, snap_rx.changed()).await;
        }
        let _ = tx.send(true);
        let _ = worker.await;
    }
}
