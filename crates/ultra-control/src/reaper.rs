//! Dual-clock sleep-aware reaper task running inside the single-writer daemon.
//!
//! Each tick checks the sleep and reboot gap, then stops each lease past a deadline, then stops
//! each lease whose account could not be read for too long. It only records stops: the stop worker
//! carries them out. Deadlines come before any account read, which can be slow.

use std::collections::HashSet;
use std::time::Duration;

use tokio::sync::watch;
use tracing::{info, warn};
use ultra_domain::{GceLeaseState, LeaseState};
use ultra_engine::{BlindVerdict, SleepDetection, blind_verdict};
use ultra_store::{AuditSeverity, RuntimeLeaseRecord};

use crate::orchestrator::{
    is_managed, observe_profile, past_deadline, record_g3_deadline_failure,
};
use crate::runtime::DaemonHandle;

/// Deadlines and blindness of v4 leases need this tick.
const RUNTIME_INTERVAL: Duration = Duration::from_secs(10);
/// The tick without a v4 lease. It is a little under 60 s, so that timer jitter does not skip one.
const IDLE_INTERVAL: Duration = Duration::from_secs(59);

/// What the reaper remembers between ticks.
#[derive(Debug, Default)]
pub struct Reaper {
    /// Start of this daemon, or the last detected sleep or reboot.
    watching_since_wall_s: Option<i64>,
    /// Generation of the last sleep or reboot that this reaper acted on.
    seen_wake: u64,
    /// Leases with a recorded blindness alert.
    blind: HashSet<String>,
}

impl Reaper {
    /// One tick. Returns the result of the clock check, or the sleep or reboot that another
    /// caller's check found since the last tick.
    pub async fn step(&mut self, daemon: &DaemonHandle) -> Result<SleepDetection, String> {
        let mut detection = daemon.trigger_clock_tick().await?;
        // The power handler also ticks the clock at a wake, and only one tick finds the gap.
        let wake = daemon.wake_state();
        let interrupted = wake.generation > self.seen_wake;
        if interrupted {
            self.seen_wake = wake.generation;
            self.watching_since_wall_s = Some(wake.wall_s);
            detection = wake.detection;
        }
        let now = daemon.now();
        let watching_since = *self.watching_since_wall_s.get_or_insert(now.wall_s);

        let leases = match daemon.ledger_read(|writer| writer.runtime_leases()).await {
            Ok(leases) => leases,
            Err(error) => return Err(error.to_string()),
        };
        let open: Vec<&RuntimeLeaseRecord> = leases
            .iter()
            .filter(|l| {
                is_managed(l)
                    && l.stop_requested_wall_s.is_none()
                    && matches!(
                        l.state,
                        LeaseState::Reserved
                            | LeaseState::Starting
                            | LeaseState::Active
                            | LeaseState::Unknown
                    )
            })
            .collect();
        let (overdue, running): (Vec<_>, Vec<_>) = open
            .iter()
            .copied()
            .partition(|l| past_deadline(l, now.wall_s, now.monotonic_ns));
        for lease in overdue {
            record_g3_deadline_failure(daemon, lease).await;
            stop(daemon, lease, "deadline", "the lease passed its deadline").await;
        }
        // After a wake, read the accounts again before judging them.
        if interrupted && daemon.provider().is_some() {
            let profiles: HashSet<&str> = open.iter().map(|l| l.profile_id.as_str()).collect();
            for profile in profiles {
                if let Err(error) = observe_profile(daemon, profile).await {
                    warn!(profile_id = %profile, %error, "account read after wake failed");
                }
            }
        }
        // The reads took time.
        let now = daemon.now();
        for lease in running {
            if past_deadline(lease, now.wall_s, now.monotonic_ns) {
                record_g3_deadline_failure(daemon, lease).await;
                stop(daemon, lease, "deadline", "the lease passed its deadline").await;
                continue;
            }
            if lease.state == LeaseState::Reserved {
                continue;
            }
            self.check_sight(daemon, lease, watching_since, now.wall_s)
                .await;
        }
        self.blind
            .retain(|id| leases.iter().any(|l| &l.lease_id == id));

        // Check overdue or sleep-interrupted GCE builder leases on every tick.
        if let Ok(gce_leases) = daemon.ledger_read(|writer| writer.gce_leases()).await {
            let overdue_gce: Vec<String> = gce_leases
                .into_iter()
                .filter(|g| {
                    g.stop_requested_wall_s.is_none()
                        && matches!(
                            g.state,
                            GceLeaseState::Reserved
                                | GceLeaseState::Starting
                                | GceLeaseState::Running
                                | GceLeaseState::Unknown
                        )
                        && (g.deadline_wall_s.is_some_and(|d| now.wall_s >= d)
                            || g.deadline_monotonic_ns
                                .is_some_and(|m| now.monotonic_ns >= m)
                            || (interrupted
                                && g.sleep_policy == ultra_domain::SleepPolicy::StopOnSleep))
                })
                .map(|g| g.lease_id)
                .collect();
            if !overdue_gce.is_empty() {
                let stop_now = now.wall_s;
                let reason = if interrupted {
                    "GCE lease passed its deadline or Mac slept"
                } else {
                    "GCE lease passed its deadline"
                };
                if let Err(error) = daemon
                    .ledger_urgent(move |w| {
                        w.record_gce_stop_targets(&overdue_gce, reason, stop_now)
                    })
                    .await
                {
                    warn!(%error, "automatic GCE deadline stop failed");
                } else {
                    daemon.gce_stop_notifier().notify_one();
                }
            }
        }
        Ok(detection)
    }

    async fn check_sight(
        &mut self,
        daemon: &DaemonHandle,
        lease: &RuntimeLeaseRecord,
        watching_since: i64,
        now: i64,
    ) {
        let Some(subject) = lease.verified_subject_id.clone() else {
            return;
        };
        let profile = lease.profile_id.clone();
        let last = daemon
            .ledger_read(move |writer| writer.verified_readings(&profile, &subject, 0, now))
            .await
            .ok()
            .and_then(|readings| readings.last().map(|r| r.checked_wall_s));
        match blind_verdict(last, lease.created_wall_s, watching_since, now) {
            BlindVerdict::Sighted => {
                self.blind.remove(&lease.lease_id);
            }
            BlindVerdict::Alert { blind_s } => {
                if self.blind.insert(lease.lease_id.clone()) {
                    warn!(lease_id = %lease.lease_id, blind_s, "no verified account reading");
                    let summary = format!(
                        "Blindness alert: no verified account reading for lease {} for {blind_s} s",
                        lease.lease_id
                    );
                    if let Err(error) = daemon
                        .ledger(move |writer| {
                            writer.record_audit(AuditSeverity::Critical, &summary, now)
                        })
                        .await
                    {
                        warn!(%error, "blindness alert not saved");
                    }
                }
            }
            BlindVerdict::Stop { blind_s } => {
                warn!(lease_id = %lease.lease_id, blind_s, "stopping a lease it cannot watch");
                stop(daemon, lease, "blind", "no verified account reading").await;
            }
        }
    }
}

async fn stop(daemon: &DaemonHandle, lease: &RuntimeLeaseRecord, kind: &str, reason: &str) {
    if let Err(error) = daemon
        .stop_leases(
            format!("reaper-{kind}:{}", lease.lease_id),
            vec![lease.lease_id.clone()],
            reason.to_string(),
        )
        .await
    {
        warn!(lease_id = %lease.lease_id, %error, "automatic stop not recorded");
    }
}

pub async fn run_reaper_loop(daemon: DaemonHandle, mut shutdown: watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(RUNTIME_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut reaper = Reaper::default();
    let mut last_step: Option<tokio::time::Instant> = None;
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    info!("reaper shutting down cleanly");
                    return;
                }
            }
            _ = interval.tick() => {
                // Without a v4 lease, keep the slower Release 1 tick.
                let watching = daemon
                    .latest_snapshot_arc()
                    .runtime_leases
                    .iter()
                    .any(|lease| lease.deadline_wall_s.is_some())
                    || daemon
                        .ledger_read(|w| w.open_gce_work_count())
                        .await
                        .unwrap_or(0)
                        > 0;
                if !watching && last_step.is_some_and(|at| at.elapsed() < IDLE_INTERVAL) {
                    continue;
                }
                last_step = Some(tokio::time::Instant::now());
                match reaper.step(&daemon).await {
                    Ok(SleepDetection::RebootDetected | SleepDetection::SleepGapDetected { .. })
                        if !crate::collectors::CollectorConfig::from_env().disabled => {
                        crate::collectors::collect_account(&daemon).await;
                    }
                    Err(e) => warn!("reaper tick failed: {e}"),
                    _ => {}
                }
            }
        }
    }
}
