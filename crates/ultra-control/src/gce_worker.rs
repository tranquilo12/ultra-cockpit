//! GCE Phase 1 orchestrator and emergency stop worker.
//!
//! Two decoupled loops:
//! - `GceOrchestrator`: dispatches pending `CREATE_INSTANCE` outbox rows (persisting `SENT`
//!   before HTTP), polls zone operations (inspecting `error.errors`), checks `Running` builds
//!   for immutable GCS `manifest.json` completion receipts (triggering immediate VM deletion
//!   instead of guest `poweroff`), and reconciles `Unknown` leases.
//! - `GceStopWorker`: dedicated `HttpGceClient` connection pool, retries `DELETE_INSTANCE`
//!   with exponential backoff (1..60s) until BOTH `get_instance == None` AND
//!   `list_managed_instances` omits the instance, then confirms release and settles once.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tracing::{info, warn};
use ultra_domain::{GceLeaseState, MicroUsd};
use ultra_provider::{
    GceDeleteOutcome, GceInsertOutcome, GceInsertRequest, GceObserver, GceOperationState,
    GceProvisioner, GceTerminator, HttpGceClient, SecretToken,
};
use ultra_store::GceLeaseRecord;

use crate::gcp_http::GcpHttpClient;
use crate::runtime::DaemonHandle;

const ORCH_INTERVAL: Duration = Duration::from_secs(5);
const STOP_IDLE_INTERVAL: Duration = Duration::from_secs(10);
const MAX_BACKOFF_S: u64 = 60;

/// Token + optional bootstrap bytes supplier so offline tests run with loopback servers
/// and zero Google ADC dependencies.
pub trait GceRuntimeAuth: Send + Sync {
    fn bearer_token(
        &self,
        project_id: &str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<SecretToken, String>> + Send + '_>,
    >;

    fn bootstrap_script(&self, expected_sha256: &str) -> Result<Vec<u8>, String>;
}

/// Production GCE auth backed by `GcpHttpClient`'s single-flight ADC token cache and
/// `ULTRA_GCE_BOOTSTRAP_PATH` (validated by SHA-256 against the approval before dispatch).
pub struct ProductionGceAuth;

impl GceRuntimeAuth for ProductionGceAuth {
    fn bearer_token(
        &self,
        project_id: &str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<SecretToken, String>> + Send + '_>,
    > {
        let project = project_id.to_string();
        Box::pin(async move {
            let (tok, _qp) = GcpHttpClient::shared()
                .google_access_token(&project)
                .await?;
            Ok(SecretToken::new(tok.expose().to_string()))
        })
    }

    fn bootstrap_script(&self, expected_sha256: &str) -> Result<Vec<u8>, String> {
        let path = std::env::var("ULTRA_GCE_BOOTSTRAP_PATH")
            .unwrap_or_else(|_| "/Users/shriramsunder/Projects/RedOrca/iso-builder/gce_bootstrap.sh".into());
        let bytes = std::fs::read(&path)
            .map_err(|e| format!("failed to read GCE bootstrap at {path}: {e}"))?;
        let actual = hex::encode(Sha256::digest(&bytes));
        if actual != expected_sha256 {
            return Err(format!(
                "GCE bootstrap SHA-256 mismatch: expected {expected_sha256}, got {actual}"
            ));
        }
        Ok(bytes)
    }
}

/// Conservative local runtime charge accrued between `started_wall_s` and `released_wall_s`.
pub fn estimate_gce_cost_uusd(lease: &GceLeaseRecord, released_wall_s: i64) -> MicroUsd {
    let start = lease.started_wall_s.unwrap_or(lease.created_wall_s);
    let dur_s = u64::try_from(released_wall_s.saturating_sub(start).max(1)).unwrap_or(1);
    let num = (lease.hourly_rate_uusd.0 as u128).saturating_mul(dur_s as u128);
    let ceil_uusd = num.saturating_add(3_599) / 3_600;
    MicroUsd(i64::try_from(ceil_uusd).unwrap_or(i64::MAX))
}

pub struct GceOrchestrator {
    client: HttpGceClient,
    auth: Arc<dyn GceRuntimeAuth>,
}

impl GceOrchestrator {
    pub fn new(client: HttpGceClient, auth: Arc<dyn GceRuntimeAuth>) -> Self {
        Self { client, auth }
    }

    pub async fn step(&self, daemon: &DaemonHandle) {
        let Ok(leases) = daemon.ledger_read(|w| w.gce_leases()).await else {
            return;
        };
        for lease in leases {
            match lease.state {
                GceLeaseState::Reserved => self.dispatch_create(daemon, &lease).await,
                GceLeaseState::Starting => self.poll_create(daemon, &lease).await,
                GceLeaseState::Running => self.check_completion(daemon, &lease).await,
                GceLeaseState::Unknown => self.reconcile_unknown(daemon, &lease).await,
                GceLeaseState::ReleaseConfirmed => {
                    let now = daemon.now().wall_s;
                    let cost = estimate_gce_cost_uusd(
                        &lease,
                        lease.release_confirmed_wall_s.unwrap_or(now),
                    );
                    let id = lease.lease_id.clone();
                    if let Err(e) = daemon
                        .ledger(move |w| w.settle_gce_lease(&id, cost, now))
                        .await
                    {
                        warn!(lease_id = %lease.lease_id, error = %e, "GCE settlement failed");
                    }
                }
                _ => {}
            }
        }
    }

    async fn dispatch_create(&self, daemon: &DaemonHandle, lease: &GceLeaseRecord) {
        if lease.stop_requested_wall_s.is_some() {
            return;
        }
        let bootstrap = match self.auth.bootstrap_script(&lease.spec.bootstrap_sha256) {
            Ok(b) => b,
            Err(reason) => {
                let now = daemon.now().wall_s;
                let id = lease.lease_id.clone();
                let _ = daemon
                    .ledger(move |w| w.record_gce_create_refusal(&id, &reason, now))
                    .await;
                return;
            }
        };
        let bearer = match self.auth.bearer_token(&lease.project_id).await {
            Ok(t) => t,
            Err(reason) => {
                let now = daemon.now().wall_s;
                let id = lease.lease_id.clone();
                let _ = daemon
                    .ledger(move |w| w.record_gce_create_refusal(&id, &reason, now))
                    .await;
                return;
            }
        };

        // Persist SENT durably before any network byte leaves this machine.
        let now = daemon.now().wall_s;
        let id = lease.lease_id.clone();
        let Ok(true) = daemon
            .ledger(move |w| w.begin_gce_create_send(&id, now))
            .await
        else {
            return;
        };

        let req = GceInsertRequest {
            request_uuid: lease.request_uuid.clone(),
            instance_name: lease.instance_name.clone(),
            build_id: lease.build_id.clone(),
            ttl_s: lease.ttl_s.0,
            spec: lease.spec.clone(),
            bootstrap_script: bootstrap,
        };
        match self.client.insert_instance(&bearer, &req).await {
            Ok(GceInsertOutcome::Accepted { operation_name }) => {
                let id = lease.lease_id.clone();
                let now = daemon.now().wall_s;
                let _ = daemon
                    .ledger(move |w| w.record_gce_create_accepted(&id, &operation_name, now))
                    .await;
            }
            Ok(GceInsertOutcome::DefiniteNonCreatingRefusal { reason, .. }) => {
                let id = lease.lease_id.clone();
                let now = daemon.now().wall_s;
                let _ = daemon
                    .ledger(move |w| w.record_gce_create_refusal(&id, &reason, now))
                    .await;
            }
            Ok(GceInsertOutcome::AlreadyExists) => {
                let id = lease.lease_id.clone();
                let now = daemon.now().wall_s;
                let _ = daemon
                    .ledger(move |w| w.record_gce_create_ambiguous(&id, "409 AlreadyExists", now))
                    .await;
            }
            Ok(GceInsertOutcome::Ambiguous { reason, .. }) => {
                let id = lease.lease_id.clone();
                let now = daemon.now().wall_s;
                let _ = daemon
                    .ledger(move |w| w.record_gce_create_ambiguous(&id, &reason, now))
                    .await;
            }
            Err(err) => {
                let id = lease.lease_id.clone();
                let reason = err.to_string();
                let now = daemon.now().wall_s;
                let _ = daemon
                    .ledger(move |w| w.record_gce_create_refusal(&id, &reason, now))
                    .await;
            }
        }
    }

    async fn poll_create(&self, daemon: &DaemonHandle, lease: &GceLeaseRecord) {
        let Ok(bearer) = self.auth.bearer_token(&lease.project_id).await else {
            return;
        };
        if let Some(op_name) = &lease.create_operation_name {
            match self
                .client
                .get_zone_operation(&bearer, &lease.project_id, &lease.zone, op_name)
                .await
            {
                Ok(GceOperationState::Pending) => return,
                Ok(GceOperationState::DoneError { message }) => {
                    let id = lease.lease_id.clone();
                    let now = daemon.now().wall_s;
                    let _ = daemon
                        .ledger(move |w| w.record_gce_create_refusal(&id, &message, now))
                        .await;
                    return;
                }
                Ok(GceOperationState::DoneOk) => {}
                Err(_) => return,
            }
        }
        if let Ok(Some(inst)) = self
            .client
            .get_instance(&bearer, &lease.project_id, &lease.zone, &lease.instance_name)
            .await
        {
            let id = lease.lease_id.clone();
            let nid = inst.numeric_id;
            let now = daemon.now().wall_s;
            let _ = daemon
                .ledger(move |w| w.record_gce_running(&id, nid.as_deref(), now))
                .await;
        }
    }

    async fn check_completion(&self, daemon: &DaemonHandle, lease: &GceLeaseRecord) {
        let Ok(bearer) = self.auth.bearer_token(&lease.project_id).await else {
            return;
        };
        if let Ok(true) = self
            .client
            .gcs_object_exists(&bearer, &lease.output_manifest_uri)
            .await
        {
            info!(lease_id = %lease.lease_id, manifest = %lease.output_manifest_uri, "GCE build manifest published; requesting immediate deletion");
            let id = lease.lease_id.clone();
            let now = daemon.now().wall_s;
            let _ = daemon
                .ledger(move |w| {
                    w.record_gce_stop_targets(&[id], "build manifest published", now)
                })
                .await;
            daemon.gce_notifier().notify_one();
            return;
        }
        if let Ok(None) = self
            .client
            .get_instance(&bearer, &lease.project_id, &lease.zone, &lease.instance_name)
            .await
        {
            // Instance gone externally (e.g. GCE maxRunDuration DELETE fired).
            let id = lease.lease_id.clone();
            let now = daemon.now().wall_s;
            let _ = daemon
                .ledger(move |w| w.record_gce_release_confirmed(&id, now))
                .await;
            daemon.gce_notifier().notify_one();
        }
    }

    async fn reconcile_unknown(&self, daemon: &DaemonHandle, lease: &GceLeaseRecord) {
        let Ok(bearer) = self.auth.bearer_token(&lease.project_id).await else {
            return;
        };
        let direct = self
            .client
            .get_instance(&bearer, &lease.project_id, &lease.zone, &lease.instance_name)
            .await;
        match direct {
            Ok(Some(inst)) => {
                let id = lease.lease_id.clone();
                let nid = inst.numeric_id;
                let now = daemon.now().wall_s;
                let _ = daemon
                    .ledger(move |w| w.record_gce_running(&id, nid.as_deref(), now))
                    .await;
            }
            Ok(None) => {
                // Only confirm absence if complete managed list also omits it.
                if let Ok(list) = self
                    .client
                    .list_managed_instances(&bearer, &lease.project_id, &lease.zone)
                    .await
                    && !list.iter().any(|i| i.name == lease.instance_name)
                {
                    let id = lease.lease_id.clone();
                    let now = daemon.now().wall_s;
                    let _ = daemon
                        .ledger(move |w| w.record_gce_release_confirmed(&id, now))
                        .await;
                }
            }
            Err(_) => {}
        }
    }
}

pub struct GceStopWorker {
    client: HttpGceClient,
    auth: Arc<dyn GceRuntimeAuth>,
    attempts: HashMap<i64, (u32, u64)>,
}

impl GceStopWorker {
    pub fn new(client: HttpGceClient, auth: Arc<dyn GceRuntimeAuth>) -> Self {
        Self {
            client,
            auth,
            attempts: HashMap::new(),
        }
    }

    pub async fn step(&mut self, daemon: &DaemonHandle) {
        let Ok(items) = daemon
            .ledger_urgent_read(|w| w.pending_gce_outbox("DELETE_INSTANCE"))
            .await
        else {
            return;
        };
        self.attempts
            .retain(|id, _| items.iter().any(|i| i.outbox_id == *id));
        let now_sample = daemon.now();
        for item in items {
            if let Some((_, due_ns)) = self.attempts.get(&item.outbox_id)
                && now_sample.monotonic_ns < *due_ns
            {
                continue;
            }
            let lease_id = item.lease_id.clone();
            let Ok(Some(lease)) = daemon.ledger_urgent_read(move |w| w.gce_lease(&lease_id)).await
            else {
                continue;
            };
            let released = self.try_delete_and_confirm(daemon, &lease, &item.request_uuid).await;
            let now = daemon.now().wall_s;
            if released {
                let id = lease.lease_id.clone();
                let _ = daemon
                    .ledger(move |w| w.record_gce_release_confirmed(&id, now))
                    .await;
                let cost = estimate_gce_cost_uusd(&lease, now);
                let id = lease.lease_id.clone();
                let _ = daemon
                    .ledger(move |w| w.settle_gce_lease(&id, cost, now))
                    .await;
                self.attempts.remove(&item.outbox_id);
            } else {
                let tries = self
                    .attempts
                    .get(&item.outbox_id)
                    .map_or(1, |(n, _)| n.saturating_add(1));
                let wait_s = 1_u64
                    .checked_shl(tries.saturating_sub(1))
                    .unwrap_or(MAX_BACKOFF_S)
                    .min(MAX_BACKOFF_S);
                let oid = item.outbox_id;
                let _ = daemon
                    .ledger(move |w| {
                        w.record_gce_delete_attempt(oid, "FAILED", Some("delete/absence unconfirmed"), now)
                    })
                    .await;
                self.attempts.insert(
                    oid,
                    (
                        tries,
                        now_sample
                            .monotonic_ns
                            .saturating_add(wait_s.saturating_mul(1_000_000_000)),
                    ),
                );
            }
        }
    }

    async fn try_delete_and_confirm(
        &self,
        _daemon: &DaemonHandle,
        lease: &GceLeaseRecord,
        request_uuid: &str,
    ) -> bool {
        let Ok(bearer) = self.auth.bearer_token(&lease.project_id).await else {
            return false;
        };
        // Verify numeric instance ID matches before issuing delete when known.
        let before = self
            .client
            .get_instance(&bearer, &lease.project_id, &lease.zone, &lease.instance_name)
            .await;
        if let Ok(Some(inst)) = &before
            && let Some(expected_nid) = &lease.numeric_instance_id
            && inst.numeric_id.as_deref() != Some(expected_nid.as_str())
        {
            warn!(lease_id = %lease.lease_id, "GCE numeric instance ID mismatch; refusing blind delete");
            return false;
        }
        match before {
            Ok(Some(_)) => {
                match self
                    .client
                    .delete_instance(
                        &bearer,
                        &lease.project_id,
                        &lease.zone,
                        &lease.instance_name,
                        request_uuid,
                    )
                    .await
                {
                    Ok(GceDeleteOutcome::Accepted { .. } | GceDeleteOutcome::NotFound) => {}
                    Err(_) => return false,
                }
            }
            Ok(None) => {}
            Err(_) => return false,
        }
        // Confirm absence via BOTH direct GET and complete managed list.
        let Ok(None) = self
            .client
            .get_instance(&bearer, &lease.project_id, &lease.zone, &lease.instance_name)
            .await
        else {
            return false;
        };
        let Ok(list) = self
            .client
            .list_managed_instances(&bearer, &lease.project_id, &lease.zone)
            .await
        else {
            return false;
        };
        !list.iter().any(|i| i.name == lease.instance_name)
    }
}

pub async fn run_gce_orchestrator(
    daemon: DaemonHandle,
    orchestrator: GceOrchestrator,
    mut shutdown: watch::Receiver<bool>,
) {
    let notify = daemon.gce_notifier();
    let mut tick = tokio::time::interval(ORCH_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    info!("GCE orchestrator shutting down cleanly");
                    return;
                }
            }
            _ = notify.notified() => orchestrator.step(&daemon).await,
            _ = tick.tick() => orchestrator.step(&daemon).await,
        }
    }
}

pub async fn run_gce_stop_worker(
    daemon: DaemonHandle,
    mut worker: GceStopWorker,
    mut shutdown: watch::Receiver<bool>,
) {
    let notify = daemon.gce_notifier();
    let mut tick = tokio::time::interval(STOP_IDLE_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    info!("GCE stop worker shutting down cleanly");
                    return;
                }
            }
            _ = notify.notified() => worker.step(&daemon).await,
            _ = tick.tick() => worker.step(&daemon).await,
        }
    }
}

#[cfg(test)]
#[path = "gce_worker_tests.rs"]
mod tests;
