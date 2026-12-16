//! The only task that deletes runtimes.
//!
//! It keeps its own [`ColabTerminator`], and so its own connection pool: a slow read, create or
//! attach elsewhere cannot delay a `DELETE`. It retries without a limit and never gives up on a
//! stop that it cannot confirm. The queue lives in the ledger, so a restart continues it.

use std::collections::HashMap;
use std::time::Duration;

use tokio::sync::watch;
use tracing::{info, warn};
use ultra_domain::HardwareSpecKey;
use ultra_provider::{
    Absence, ColabTerminator, DeleteOutcome, ProviderError, Provisioner, RuntimeResource,
    Terminator, VerifiedSession,
};
use ultra_store::{
    CreateResolution, OPERATOR_QUIET_PERIOD_S, ProviderOpKind, ProviderOpState,
    ProviderOperationRecord, ReleaseEvidence, RuntimeLeaseRecord, StopEffect,
};
use uuid::Uuid;

use crate::orchestrator::{record_absence, record_sighting};
use crate::runtime::DaemonHandle;

const MAX_BACKOFF_S: u64 = 60;
/// Longest wait between two looks at the queue, if nothing wakes the worker.
const IDLE_INTERVAL: Duration = Duration::from_secs(30);

/// The wait before the next attempt: 1, 2, 4, ... 60 seconds.
fn backoff_s(attempts: u32) -> u64 {
    1_u64
        .checked_shl(attempts.saturating_sub(1))
        .unwrap_or(MAX_BACKOFF_S)
        .min(MAX_BACKOFF_S)
}

#[derive(Debug, Clone, Copy)]
struct Schedule {
    attempts: u32,
    due_monotonic_ns: u64,
}

/// What happened to one `DELETE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delete {
    /// The intent could not be saved, so nothing left this Mac.
    NotSent,
    Accepted,
    /// Sent, and not accepted or not answered.
    Other,
}

/// How one attempt ended, if it did not release the lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attempt {
    Released,
    /// Nothing failed, but the evidence does not allow a release yet.
    Waiting,
    Failed,
}

pub struct StopWorker {
    daemon: DaemonHandle,
    terminator: ColabTerminator,
    schedule: HashMap<i64, Schedule>,
}

impl StopWorker {
    /// `Ok(None)` if the daemon has no provider access.
    pub fn new(daemon: DaemonHandle) -> Result<Option<Self>, ProviderError> {
        let Some(provider) = daemon.provider() else {
            return Ok(None);
        };
        Ok(Some(Self {
            terminator: provider.new_terminator()?,
            daemon,
            schedule: HashMap::new(),
        }))
    }

    /// Try each stop that is due. Returns the time until the next one, if any is queued.
    pub async fn step(&mut self) -> Option<Duration> {
        let effects = match self
            .daemon
            .ledger_urgent_read(|writer| writer.pending_stop_effects())
            .await
        {
            Ok(effects) => effects,
            Err(error) => {
                warn!(%error, "cannot read the stop queue");
                return Some(Duration::from_secs(1));
            }
        };
        self.schedule
            .retain(|id, _| effects.iter().any(|e| e.outbox_id == *id));
        for effect in &effects {
            let now = self.daemon.now().monotonic_ns;
            if self
                .schedule
                .get(&effect.outbox_id)
                .is_some_and(|s| now < s.due_monotonic_ns)
            {
                continue;
            }
            if self.attempt(effect).await == Attempt::Released {
                self.schedule.remove(&effect.outbox_id);
                self.daemon.settlement_notifier().notify_one();
                continue;
            }
            let attempts = self
                .schedule
                .get(&effect.outbox_id)
                .map_or(1, |s| s.attempts.saturating_add(1));
            self.schedule.insert(
                effect.outbox_id,
                Schedule {
                    attempts,
                    due_monotonic_ns: self
                        .daemon
                        .now()
                        .monotonic_ns
                        .saturating_add(backoff_s(attempts).saturating_mul(1_000_000_000)),
                },
            );
        }
        let now = self.daemon.now().monotonic_ns;
        self.schedule
            .values()
            .map(|s| Duration::from_nanos(s.due_monotonic_ns.saturating_sub(now)))
            .min()
    }

    async fn finish(&self, outbox_id: i64, attempt: Attempt) -> Attempt {
        let now = self.daemon.now().wall_s;
        let failed = attempt == Attempt::Failed;
        if let Err(error) = self
            .daemon
            .ledger_urgent(move |writer| writer.finish_stop_attempt(outbox_id, failed, now))
            .await
        {
            warn!(%error, "stop attempt result not saved");
        }
        attempt
    }

    async fn attempt(&mut self, effect: &StopEffect) -> Attempt {
        let (lease_id, outbox_id) = (effect.lease_id.clone(), effect.outbox_id);
        let Ok(lease) = self
            .daemon
            .ledger_urgent_read(move |writer| writer.runtime_lease(&lease_id))
            .await
        else {
            return Attempt::Failed;
        };
        let now = self.daemon.now().wall_s;
        if matches!(
            lease.state,
            ultra_domain::LeaseState::ReleaseConfirmed
                | ultra_domain::LeaseState::Settling
                | ultra_domain::LeaseState::Released
                | ultra_domain::LeaseState::Voided
        ) {
            let closed = self
                .daemon
                .ledger_urgent(move |writer| writer.close_stop_effect(outbox_id, now))
                .await;
            return if closed.is_ok() {
                Attempt::Released
            } else {
                Attempt::Failed
            };
        }
        if let Err(error) = self
            .daemon
            .ledger_urgent(move |writer| writer.begin_stop_attempt(outbox_id, now))
            .await
        {
            warn!(%error, "stop attempt not saved");
            return Attempt::Failed;
        }
        // A lease from before the upgrade names no runtime. Only a person can stop it.
        let (Some(name), Some(create), false) = (
            lease.runtime_name(),
            lease.create.clone(),
            lease.quarantined,
        ) else {
            warn!(lease_id = %lease.lease_id, "no runtime name: stop it in Google Colab");
            return self.finish(outbox_id, Attempt::Failed).await;
        };
        let Some(session) = self.session_for(&lease).await else {
            return self.finish(outbox_id, Attempt::Failed).await;
        };

        let lease = match self
            .delete(&lease, &session, &create.runtime_id, &name)
            .await
        {
            Delete::NotSent => return self.finish(outbox_id, Attempt::Failed).await,
            // The provider only accepts a delete of a runtime that it holds. That is a sighting:
            // the create landed, and it cannot produce a second runtime.
            Delete::Accepted if lease.create_unresolved() => self.sighted_by_delete(lease).await,
            Delete::Accepted | Delete::Other => lease,
        };
        let absence = self.terminator.verify_absent(&session, &name).await;
        let outcome = match absence {
            Absence::Present => {
                self.note_still_present(&lease, &session, &name).await;
                Attempt::Failed
            }
            Absence::Incomplete => Attempt::Failed,
            Absence::Absent if lease.create_unresolved() => {
                self.wait_out_create(&lease).await;
                Attempt::Waiting
            }
            Absence::Absent => {
                let released = self
                    .daemon
                    .ledger_urgent(move |writer| {
                        writer.ack_stop_outbox_and_confirm_release(
                            outbox_id,
                            ReleaseEvidence::VerifiedAbsent,
                            now,
                        )
                    })
                    .await;
                match released {
                    Ok(lease_id) => {
                        info!(%lease_id, "runtime removal confirmed");
                        crate::orchestrator::record_g1_teardown(&self.daemon, &lease, now).await;
                        return Attempt::Released;
                    }
                    Err(error) => {
                        warn!(%error, "release not saved");
                        Attempt::Failed
                    }
                }
            }
        };
        self.finish(outbox_id, outcome).await
    }

    async fn session_for(
        &self,
        lease: &RuntimeLeaseRecord,
    ) -> Option<std::sync::Arc<VerifiedSession>> {
        let provider = self.daemon.provider()?;
        let account = self.daemon.account(&lease.profile_id).await?;
        provider
            .session(&account, lease.verified_subject_id.as_deref())
            .await
            .inspect_err(|error| {
                warn!(profile_id = %lease.profile_id, %error, "no provider session for a stop");
            })
            .ok()
    }

    async fn sighted_by_delete(&self, lease: RuntimeLeaseRecord) -> RuntimeLeaseRecord {
        let (Some(create), Some(spec)) = (
            lease.create.as_ref(),
            HardwareSpecKey::parse_canonical(&lease.hardware_key),
        ) else {
            return lease;
        };
        let runtime = RuntimeResource {
            name: format!("runtimes/{}", create.runtime_id),
            spec,
            version: None,
        };
        record_sighting(&self.daemon, &lease, runtime).await;
        let id = lease.lease_id.clone();
        self.daemon
            .ledger_urgent_read(move |writer| writer.runtime_lease(&id))
            .await
            .unwrap_or(lease)
    }

    /// Send one `DELETE` with its own durable record.
    async fn delete(
        &self,
        lease: &RuntimeLeaseRecord,
        session: &VerifiedSession,
        runtime_id: &str,
        name: &str,
    ) -> Delete {
        let request_id = Uuid::new_v4().to_string();
        let step = |state: ProviderOpState, operation: Option<String>, http: Option<u16>| {
            let (lease_id, request_id, runtime_id) = (
                lease.lease_id.clone(),
                request_id.clone(),
                runtime_id.to_string(),
            );
            let now = self.daemon.now().wall_s;
            self.daemon.ledger_urgent(move |writer| {
                writer.record_provider_operation(&ProviderOperationRecord {
                    lease_id: &lease_id,
                    op_kind: ProviderOpKind::Delete,
                    request_id: &request_id,
                    runtime_id: &runtime_id,
                    operation_name: operation.as_deref(),
                    state,
                    http_status: http,
                    wall_s: now,
                })
            })
        };
        for state in [ProviderOpState::Intent, ProviderOpState::Sent] {
            if let Err(error) = step(state, None, None).await {
                warn!(%error, "delete intent not saved");
                return Delete::NotSent;
            }
        }
        let (state, operation, status) = match self.terminator.delete_runtime(session, name).await {
            Ok(DeleteOutcome::Accepted { operation_name }) => {
                (ProviderOpState::Accepted, operation_name, None)
            }
            // The provider did not accept this delete. Only the absence check can tell
            // whether the runtime is gone.
            Ok(DeleteOutcome::NotFoundAcceptanceUnobserved) => {
                (ProviderOpState::Failed, None, Some(404))
            }
            Err(error) => {
                warn!(lease_id = %lease.lease_id, %error, "delete failed");
                if let Some(provider) = self.daemon.provider() {
                    provider.note_error(&lease.profile_id, &error).await;
                }
                let status = match error {
                    ProviderError::Status { status, .. } => Some(status),
                    _ => None,
                };
                (ProviderOpState::Failed, None, status)
            }
        };
        let accepted = state == ProviderOpState::Accepted;
        if let Err(error) = step(state, operation, status).await {
            warn!(%error, "delete result not saved");
        }
        if accepted {
            Delete::Accepted
        } else {
            Delete::Other
        }
    }

    /// The runtime still exists. If the daemon never bound it, bind it now.
    async fn note_still_present(
        &self,
        lease: &RuntimeLeaseRecord,
        session: &VerifiedSession,
        name: &str,
    ) {
        if lease.runtime_id.is_some() {
            return;
        }
        if let Some(provider) = self.daemon.provider()
            && let Ok(Some(runtime)) = provider.provisioner().get_runtime(session, name).await
        {
            record_sighting(&self.daemon, lease, runtime).await;
        }
    }

    /// Absent, but the create can still land. Count the proof of absence; after the quiet period
    /// a person can confirm it.
    async fn wait_out_create(&self, lease: &RuntimeLeaseRecord) {
        let Some(create) = &lease.create else { return };
        let now = self.daemon.now().wall_s;
        if create.state == ProviderOpState::Accepted
            && now - create.updated_wall_s >= OPERATOR_QUIET_PERIOD_S
        {
            let id = lease.lease_id.clone();
            let _ = self
                .daemon
                .ledger_urgent(move |writer| {
                    writer.record_create_resolution(
                        &id,
                        &CreateResolution::Ambiguous { http_status: None },
                        now,
                    )
                })
                .await;
        }
        record_absence(&self.daemon, lease).await;
    }
}

/// Run until shutdown. A stop request wakes the worker at once.
pub async fn run_stop_worker(mut worker: StopWorker, mut shutdown: watch::Receiver<bool>) {
    let notify = worker.daemon.stop_notifier();
    loop {
        if *shutdown.borrow() {
            break;
        }
        // Shutdown can interrupt an attempt: the queue row stays, and the next start resumes it.
        let next = tokio::select! {
            _ = shutdown.changed() => break,
            next = worker.step() => next,
        };
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = notify.notified() => {
                // A new stop must not wait out the backoff of an older one.
                worker.schedule.clear();
            }
            _ = tokio::time::sleep(next.unwrap_or(IDLE_INTERVAL).min(IDLE_INTERVAL)) => {}
        }
    }
    info!("stop worker shutting down cleanly");
}

#[cfg(test)]
mod tests {
    use super::backoff_s;

    #[test]
    fn backoff_doubles_to_a_60_s_cap() {
        let waits: Vec<u64> = (1..=9).map(backoff_s).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        assert_eq!(backoff_s(u32::MAX), 60);
        assert_eq!(backoff_s(0), 1);
    }
}
