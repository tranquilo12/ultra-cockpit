//! GCE Phase 1 orchestrator and emergency stop worker.
//!
//! Two decoupled loops sharing only `in_flight_creates`:
//! - `GceOrchestrator`: validates bootstrap & profile-bound credentials, persists `STARTING` +
//!   `DISPATCHED` before sending `instances.insert` (enforcing deadline + remaining TTL clamp),
//!   reconciles post-crash `DISPATCHED` / `UNKNOWN` leases via `list_insert_operations`, validates
//!   manifest contents (status, build_id, bundle URI/gen/sha256, ISO URI/gen/sha256) before
//!   triggering deletion, and settles once.
//! - `GceStopWorker`: dedicated `HttpGceClient` connection pool and dedicated `gce_stop_notify`
//!   channel. Never confirms release or settles while `create_outcome` is `DISPATCHED` or
//!   `OPERATION_PENDING`. Deletes only verified owned instances (labels + numeric ID when known),
//!   confirms complete paginated absence, requires quiet window + 2 consecutive observations for
//!   `AMBIGUOUS` creates, and wakes at the earliest retry deadline.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tracing::{info, warn};
use ultra_domain::{GceCreateOutcome, GceLeaseState, MicroUsd};
use ultra_provider::{
    GceDeleteOutcome, GceInsertOpInfo, GceInsertOutcome, GceInsertRequest, GceObserver,
    GceOperationState, GceProvisioner, GceTerminator, HttpGceClient, ProviderError, SecretToken,
};
use ultra_store::GceLeaseRecord;

use crate::gcp_http::GcpHttpClient;
use crate::runtime::DaemonHandle;

const ORCH_INTERVAL: Duration = Duration::from_secs(5);
const STOP_IDLE_INTERVAL: Duration = Duration::from_secs(10);
const MAX_BACKOFF_S: u64 = 60;
const DEFAULT_AMBIGUOUS_QUIET_S: i64 = 60;
const MIN_BILLABLE_S: u64 = 60;

/// Profile-scoped credential binding for GCE API calls.
#[derive(Debug, Clone)]
pub struct GceAuthTarget {
    pub profile_id: String,
    pub verified_subject_id: String,
    pub project_id: String,
    pub adc_credentials_path: Option<String>,
    pub gcloud_config: Option<String>,
}

/// Shared coordination between `GceOrchestrator` and `GceStopWorker`.
pub struct SharedGceState {
    in_flight_creates: Mutex<HashSet<String>>,
    pub ambiguous_quiet_s: i64,
}

impl Default for SharedGceState {
    fn default() -> Self {
        Self::new(DEFAULT_AMBIGUOUS_QUIET_S)
    }
}

impl SharedGceState {
    pub fn new(ambiguous_quiet_s: i64) -> Self {
        Self {
            in_flight_creates: Mutex::new(HashSet::new()),
            ambiguous_quiet_s: ambiguous_quiet_s.max(0),
        }
    }

    fn contains_in_flight(&self, lease_id: &str) -> bool {
        self.in_flight_creates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(lease_id)
    }

    fn mark_in_flight(self: &Arc<Self>, lease_id: String) -> InFlightGuard {
        self.in_flight_creates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(lease_id.clone());
        InFlightGuard {
            state: Arc::clone(self),
            lease_id,
        }
    }
}

struct InFlightGuard {
    state: Arc<SharedGceState>,
    lease_id: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.state
            .in_flight_creates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.lease_id);
    }
}

/// Token + optional bootstrap bytes supplier so offline tests run with loopback servers
/// and zero Google ADC dependencies.
pub trait GceRuntimeAuth: Send + Sync {
    fn bearer_token(
        &self,
        target: &GceAuthTarget,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<SecretToken, String>> + Send + '_>,
    >;

    fn bootstrap_script(&self, expected_sha256: &str) -> Result<Vec<u8>, String>;
}

/// Production GCE auth backed by the approved account profile's ADC/gcloud config,
/// subject verification against OpenID `userinfo`, and `ULTRA_GCE_BOOTSTRAP_PATH`.
pub struct ProductionGceAuth;

impl GceRuntimeAuth for ProductionGceAuth {
    fn bearer_token(
        &self,
        target: &GceAuthTarget,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<SecretToken, String>> + Send + '_>,
    > {
        let target = target.clone();
        Box::pin(async move {
            let cred_id = format!("acct-{}", target.profile_id);
            let client = GcpHttpClient::shared();
            let (tok, _qp) = client
                .google_access_token_for(
                    &cred_id,
                    target.adc_credentials_path.as_deref(),
                    target.gcloud_config.as_deref(),
                    &target.project_id,
                )
                .await?;
            client
                .verify_google_subject(&tok, &target.verified_subject_id)
                .await?;
            Ok(SecretToken::new(tok.expose().to_string()))
        })
    }

    fn bootstrap_script(&self, expected_sha256: &str) -> Result<Vec<u8>, String> {
        let path = std::env::var("ULTRA_GCE_BOOTSTRAP_PATH").unwrap_or_else(|_| {
            "/Users/shriramsunder/Projects/RedOrca/iso-builder/gce_bootstrap.sh".into()
        });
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

async fn resolve_auth_target(
    daemon: &DaemonHandle,
    lease: &GceLeaseRecord,
) -> Result<GceAuthTarget, String> {
    let Some(account) = daemon.account(&lease.profile_id).await else {
        return Err(format!(
            "approved account profile '{}' not found for GCE lease",
            lease.profile_id
        ));
    };
    if let Some(ref proj) = account.gcp_project_id
        && proj != &lease.project_id
    {
        return Err(format!(
            "account '{}' GCP project '{proj}' does not match lease project '{}'",
            lease.profile_id, lease.project_id
        ));
    }
    Ok(GceAuthTarget {
        profile_id: account.profile_id,
        verified_subject_id: lease.verified_subject_id.clone(),
        project_id: lease.project_id.clone(),
        adc_credentials_path: account.adc_credentials_path,
        gcloud_config: account.gcloud_config,
    })
}

/// Conservative local runtime charge accrued between `started_wall_s` and `released_wall_s`,
/// applying Google Compute Engine's 1-minute minimum billing floor.
pub fn estimate_gce_cost_uusd(lease: &GceLeaseRecord, released_wall_s: i64) -> MicroUsd {
    let start = lease.started_wall_s.unwrap_or(lease.created_wall_s);
    let dur_s = u64::try_from(released_wall_s.saturating_sub(start).max(0))
        .unwrap_or(MIN_BILLABLE_S)
        .max(MIN_BILLABLE_S);
    let num = (lease.hourly_rate_uusd.0 as u128).saturating_mul(dur_s as u128);
    let ceil_uusd = num.saturating_add(3_599) / 3_600;
    MicroUsd(i64::try_from(ceil_uusd).unwrap_or(i64::MAX))
}

/// Shared complete absence check: requires BOTH direct GET == 404 AND paginated managed list
/// omitting `lease.instance_name`. Never confirms release on a single 404.
async fn confirm_complete_absence(
    client: &HttpGceClient,
    bearer: &SecretToken,
    lease: &GceLeaseRecord,
) -> Result<bool, ProviderError> {
    if client
        .get_instance(bearer, &lease.project_id, &lease.zone, &lease.instance_name)
        .await?
        .is_some()
    {
        return Ok(false);
    }
    let list = client
        .list_managed_instances(bearer, &lease.project_id, &lease.zone)
        .await?;
    Ok(!list.iter().any(|i| i.name == lease.instance_name))
}

fn is_lower_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[derive(Debug, PartialEq, Eq)]
enum ManifestVerdict {
    Succeeded,
    Failed(String),
    Invalid(String),
}

/// Clears `gce_workers_ready` on drop so any worker exit or panic disables admission.
pub struct GceWorkerExitGuard(DaemonHandle);

impl GceWorkerExitGuard {
    pub fn new(daemon: DaemonHandle) -> Self {
        Self(daemon)
    }
}

impl Drop for GceWorkerExitGuard {
    fn drop(&mut self) {
        self.0.clear_gce_workers_ready();
    }
}

fn valid_numeric_id(id: Option<&str>) -> Option<&str> {
    id.filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

fn select_matching_insert_op(
    ops: Vec<GceInsertOpInfo>,
    request_uuid: &str,
) -> Option<GceInsertOpInfo> {
    ops.into_iter()
        .find(|op| op.client_operation_id.as_deref() == Some(request_uuid))
}

fn validate_manifest_json(lease: &GceLeaseRecord, v: &Value) -> ManifestVerdict {
    let Some(obj) = v.as_object() else {
        return ManifestVerdict::Invalid("manifest is not a JSON object".into());
    };
    if obj.get("build_id").and_then(Value::as_str) != Some(lease.build_id.as_str()) {
        return ManifestVerdict::Invalid("manifest build_id mismatch".into());
    }
    if obj.get("bundle_uri").and_then(Value::as_str) != Some(lease.spec.bundle_gcs_uri.as_str()) {
        return ManifestVerdict::Invalid("manifest bundle_uri mismatch".into());
    }
    if obj.get("bundle_generation").and_then(Value::as_str)
        != Some(lease.spec.bundle_generation.as_str())
    {
        return ManifestVerdict::Invalid("manifest bundle_generation mismatch".into());
    }
    if obj.get("bundle_sha256").and_then(Value::as_str) != Some(lease.spec.bundle_sha256.as_str())
    {
        return ManifestVerdict::Invalid("manifest bundle_sha256 mismatch".into());
    }
    let status = obj.get("status").and_then(Value::as_str).unwrap_or("");
    if status == "FAILED" {
        let msg = obj
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("build reported FAILED")
            .to_string();
        return ManifestVerdict::Failed(msg);
    }
    if status != "SUCCEEDED" {
        return ManifestVerdict::Invalid(format!("unexpected manifest status '{status}'"));
    }
    let expected_prefix = format!(
        "{}/{}/",
        lease.spec.output_gcs_prefix.trim_end_matches('/'),
        lease.build_id
    );
    let valid_iso_uri = obj
        .get("iso_gcs_uri")
        .and_then(Value::as_str)
        .and_then(|u| u.strip_prefix(&expected_prefix))
        .is_some_and(|rel| rel.len() > 4 && !rel.contains('/') && rel.ends_with(".iso"));
    if !valid_iso_uri {
        return ManifestVerdict::Invalid("manifest iso_gcs_uri must name an .iso under build prefix".into());
    }
    let valid_iso_gen = obj
        .get("iso_generation")
        .and_then(Value::as_str)
        .is_some_and(|g| {
            !g.is_empty()
                && g.bytes().all(|b| b.is_ascii_digit())
                && g.parse::<u64>().is_ok_and(|n| n > 0)
        });
    if !valid_iso_gen {
        return ManifestVerdict::Invalid("manifest iso_generation must be a positive integer".into());
    }
    if !obj
        .get("sha256")
        .and_then(Value::as_str)
        .is_some_and(is_lower_hex64)
    {
        return ManifestVerdict::Invalid("manifest sha256 invalid".into());
    }
    ManifestVerdict::Succeeded
}

pub struct GceOrchestrator {
    client: HttpGceClient,
    auth: Arc<dyn GceRuntimeAuth>,
    shared: Arc<SharedGceState>,
}

impl GceOrchestrator {
    pub fn new(client: HttpGceClient, auth: Arc<dyn GceRuntimeAuth>) -> Self {
        Self::with_shared(client, auth, Arc::new(SharedGceState::default()))
    }

    pub fn with_shared(
        client: HttpGceClient,
        auth: Arc<dyn GceRuntimeAuth>,
        shared: Arc<SharedGceState>,
    ) -> Self {
        Self {
            client,
            auth,
            shared,
        }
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
        if lease.stop_requested_wall_s.is_some() || lease.create_sent {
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
        let target = match resolve_auth_target(daemon, lease).await {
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
        let bearer = match self.auth.bearer_token(&target).await {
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

        // Hold in_flight_creates BEFORE committing DISPATCHED so Stop All never races dispatch.
        let _guard = self.shared.mark_in_flight(lease.lease_id.clone());

        // Persist STARTING + DISPATCHED durably (and enforce deadline/TTL clamp) before sending.
        let now_sample = daemon.now();
        let id = lease.lease_id.clone();
        let Ok(Some(effective_ttl_s)) = daemon
            .ledger(move |w| w.begin_gce_create_send(&id, now_sample.wall_s, now_sample.monotonic_ns))
            .await
        else {
            return;
        };

        let req = GceInsertRequest {
            lease_id: lease.lease_id.clone(),
            request_uuid: lease.request_uuid.clone(),
            instance_name: lease.instance_name.clone(),
            build_id: lease.build_id.clone(),
            ttl_s: effective_ttl_s,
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
            Err(ProviderError::InvalidArgument(msg)) => {
                let id = lease.lease_id.clone();
                let reason = msg.to_string();
                let now = daemon.now().wall_s;
                let _ = daemon
                    .ledger(move |w| w.record_gce_create_refusal(&id, &reason, now))
                    .await;
            }
            Err(err) => {
                let id = lease.lease_id.clone();
                let reason = err.to_string();
                let now = daemon.now().wall_s;
                let _ = daemon
                    .ledger(move |w| w.record_gce_create_ambiguous(&id, &reason, now))
                    .await;
            }
        }
        daemon.gce_stop_notifier().notify_one();
    }

    async fn poll_create(&self, daemon: &DaemonHandle, lease: &GceLeaseRecord) {
        let Ok(target) = resolve_auth_target(daemon, lease).await else {
            return;
        };
        let Ok(bearer) = self.auth.bearer_token(&target).await else {
            return;
        };
        if lease.create_outcome == GceCreateOutcome::Dispatched
            && !self.shared.contains_in_flight(&lease.lease_id)
        {
            match self
                .client
                .list_insert_operations(&bearer, &lease.project_id, &lease.zone, &lease.instance_name)
                .await
            {
                Ok(ops) => {
                    let now = daemon.now().wall_s;
                    let id = lease.lease_id.clone();
                    if let Some(op) = select_matching_insert_op(ops, &lease.request_uuid) {
                        match op.state {
                            GceOperationState::Pending => {
                                let name = op.name;
                                let _ = daemon
                                    .ledger(move |w| w.record_gce_create_accepted(&id, &name, now))
                                    .await;
                            }
                            GceOperationState::DoneError { message } => {
                                let _ = daemon
                                    .ledger(move |w| w.record_gce_create_refusal(&id, &message, now))
                                    .await;
                            }
                            GceOperationState::DoneOk => {
                                let _ = daemon
                                    .ledger(move |w| w.record_gce_create_op_succeeded(&id, now))
                                    .await;
                            }
                        }
                    } else {
                        let _ = daemon
                            .ledger(move |w| {
                                w.record_gce_create_ambiguous(
                                    &id,
                                    "crash recovery: no matching insert operation found",
                                    now,
                                )
                            })
                            .await;
                    }
                }
                Err(_) => return,
            }
            return;
        }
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
                Ok(GceOperationState::DoneOk) => {
                    let id = lease.lease_id.clone();
                    let now = daemon.now().wall_s;
                    let _ = daemon
                        .ledger(move |w| w.record_gce_create_op_succeeded(&id, now))
                        .await;
                }
                Err(_) => return,
            }
        }
        if let Ok(Some(inst)) = self
            .client
            .get_instance(&bearer, &lease.project_id, &lease.zone, &lease.instance_name)
            .await
        {
            let id = lease.lease_id.clone();
            let _ = daemon
                .ledger(move |w| w.reset_gce_absence_observations(&id))
                .await;
            let Some(observed_nid) = valid_numeric_id(inst.numeric_id.as_deref()) else {
                let id = lease.lease_id.clone();
                let now = daemon.now().wall_s;
                let _ = daemon
                    .ledger(move |w| {
                        w.record_gce_reconciliation_hold(
                            &id,
                            "instance missing valid numeric ID during adoption",
                            now,
                        )
                    })
                    .await;
                return;
            };
            let id_ok = lease
                .numeric_instance_id
                .as_deref()
                .is_none_or(|expected| observed_nid == expected);
            if !inst.is_owned_by(&lease.lease_id, &lease.build_id) || !id_ok {
                let id = lease.lease_id.clone();
                let now = daemon.now().wall_s;
                let _ = daemon
                    .ledger(move |w| {
                        w.record_gce_reconciliation_hold(
                            &id,
                            "instance name collision: ownership labels or ID do not match lease",
                            now,
                        )
                    })
                    .await;
                return;
            }
            let id = lease.lease_id.clone();
            let nid = observed_nid.to_string();
            let now = daemon.now().wall_s;
            let _ = daemon
                .ledger(move |w| w.record_gce_running(&id, Some(&nid), now))
                .await;
        }
    }

    async fn check_completion(&self, daemon: &DaemonHandle, lease: &GceLeaseRecord) {
        let Ok(target) = resolve_auth_target(daemon, lease).await else {
            return;
        };
        let Ok(bearer) = self.auth.bearer_token(&target).await else {
            return;
        };
        if let Ok(Some(manifest)) = self
            .client
            .gcs_download_json(&bearer, &lease.output_manifest_uri)
            .await
        {
            match validate_manifest_json(lease, &manifest) {
                ManifestVerdict::Succeeded => {
                    info!(lease_id = %lease.lease_id, manifest = %lease.output_manifest_uri, "validated GCE build manifest; requesting immediate deletion");
                    let id = lease.lease_id.clone();
                    let now = daemon.now().wall_s;
                    let _ = daemon
                        .ledger(move |w| {
                            w.record_gce_stop_targets(&[id], "build manifest validated", now)
                        })
                        .await;
                    daemon.gce_stop_notifier().notify_one();
                    return;
                }
                ManifestVerdict::Failed(err_msg) => {
                    warn!(lease_id = %lease.lease_id, error = %err_msg, "GCE build manifest reported FAILED; requesting immediate deletion");
                    let id = lease.lease_id.clone();
                    let now = daemon.now().wall_s;
                    let reason = format!("build failed: {err_msg}");
                    let _ = daemon
                        .ledger(move |w| w.record_gce_stop_targets(&[id], &reason, now))
                        .await;
                    daemon.gce_stop_notifier().notify_one();
                    return;
                }
                ManifestVerdict::Invalid(reason) => {
                    warn!(lease_id = %lease.lease_id, %reason, "ignoring invalid/mismatched GCE manifest");
                }
            }
        }
        // Only confirm external release when BOTH direct GET == 404 AND paginated list omit it.
        if let Ok(true) = confirm_complete_absence(&self.client, &bearer, lease).await {
            let id = lease.lease_id.clone();
            let now = daemon.now().wall_s;
            let min_quiet = self.shared.ambiguous_quiet_s;
            let _ = daemon
                .ledger(move |w| w.record_gce_release_confirmed(&id, now, min_quiet))
                .await;
        }
    }

    async fn reconcile_unknown(&self, daemon: &DaemonHandle, lease: &GceLeaseRecord) {
        let Ok(target) = resolve_auth_target(daemon, lease).await else {
            return;
        };
        let Ok(bearer) = self.auth.bearer_token(&target).await else {
            return;
        };
        let ops = match self
            .client
            .list_insert_operations(&bearer, &lease.project_id, &lease.zone, &lease.instance_name)
            .await
        {
            Ok(ops) => ops,
            Err(_) => return,
        };
        if let Some(op) = select_matching_insert_op(ops, &lease.request_uuid) {
            let id = lease.lease_id.clone();
            let now = daemon.now().wall_s;
            match op.state {
                GceOperationState::Pending => {
                    let name = op.name;
                    let _ = daemon
                        .ledger(move |w| w.record_gce_create_accepted(&id, &name, now))
                        .await;
                    return;
                }
                GceOperationState::DoneError { message } => {
                    let _ = daemon
                        .ledger(move |w| w.record_gce_create_refusal(&id, &message, now))
                        .await;
                    return;
                }
                GceOperationState::DoneOk => {
                    let _ = daemon
                        .ledger(move |w| w.record_gce_create_op_succeeded(&id, now))
                        .await;
                }
            }
        }
        match self
            .client
            .get_instance(&bearer, &lease.project_id, &lease.zone, &lease.instance_name)
            .await
        {
            Ok(Some(inst)) => {
                let id = lease.lease_id.clone();
                let _ = daemon
                    .ledger(move |w| w.reset_gce_absence_observations(&id))
                    .await;
                let Some(observed_nid) = valid_numeric_id(inst.numeric_id.as_deref()) else {
                    let id = lease.lease_id.clone();
                    let now = daemon.now().wall_s;
                    let _ = daemon
                        .ledger(move |w| {
                            w.record_gce_reconciliation_hold(
                                &id,
                                "409/unknown instance missing valid numeric ID; refusing adoption",
                                now,
                            )
                        })
                        .await;
                    return;
                };
                let id_ok = lease
                    .numeric_instance_id
                    .as_deref()
                    .is_none_or(|expected| observed_nid == expected);
                if !inst.is_owned_by(&lease.lease_id, &lease.build_id) || !id_ok {
                    let id = lease.lease_id.clone();
                    let now = daemon.now().wall_s;
                    let _ = daemon
                        .ledger(move |w| {
                            w.record_gce_reconciliation_hold(
                                &id,
                                "409/unknown instance name belongs to foreign VM; refusing adoption",
                                now,
                            )
                        })
                        .await;
                    return;
                }
                let id = lease.lease_id.clone();
                let nid = observed_nid.to_string();
                let now = daemon.now().wall_s;
                let _ = daemon
                    .ledger(move |w| w.record_gce_running(&id, Some(&nid), now))
                    .await;
            }
            Ok(None) => {
                match confirm_complete_absence(&self.client, &bearer, lease).await {
                    Ok(true) => {
                        let now = daemon.now().wall_s;
                        let id = lease.lease_id.clone();
                        if let Ok((checks, _first)) = daemon
                            .ledger(move |w| w.record_gce_absence_observation(&id, now))
                            .await
                        {
                            let last_attempt = lease
                                .last_create_attempt_wall_s
                                .unwrap_or(lease.created_wall_s);
                            let min_quiet = self.shared.ambiguous_quiet_s;
                            if checks >= 2 && now.saturating_sub(last_attempt) >= min_quiet {
                                let id = lease.lease_id.clone();
                                let _ = daemon
                                    .ledger(move |w| {
                                        w.record_gce_release_confirmed(&id, now, min_quiet)
                                    })
                                    .await;
                            }
                        }
                    }
                    Ok(false) => {
                        let id = lease.lease_id.clone();
                        let _ = daemon
                            .ledger(move |w| w.reset_gce_absence_observations(&id))
                            .await;
                    }
                    Err(_) => {}
                }
            }
            Err(_) => {}
        }
    }
}

pub struct GceStopWorker {
    client: HttpGceClient,
    auth: Arc<dyn GceRuntimeAuth>,
    shared: Arc<SharedGceState>,
    attempts: HashMap<i64, (u32, u64)>,
}

enum StopOutcome {
    Done,
    RetryLater,
}

impl GceStopWorker {
    pub fn new(client: HttpGceClient, auth: Arc<dyn GceRuntimeAuth>) -> Self {
        Self::with_shared(client, auth, Arc::new(SharedGceState::default()))
    }

    pub fn with_shared(
        client: HttpGceClient,
        auth: Arc<dyn GceRuntimeAuth>,
        shared: Arc<SharedGceState>,
    ) -> Self {
        Self {
            client,
            auth,
            shared,
            attempts: HashMap::new(),
        }
    }

    /// Runs one pass over pending `DELETE_INSTANCE` intents. Returns the earliest backoff
    /// duration until the next retry is due so the loop wakes promptly.
    pub async fn step(&mut self, daemon: &DaemonHandle) -> Option<Duration> {
        let Ok(items) = daemon
            .ledger_urgent_read(|w| w.pending_gce_outbox("DELETE_INSTANCE"))
            .await
        else {
            return None;
        };
        self.attempts
            .retain(|id, _| items.iter().any(|i| i.outbox_id == *id));
        let now_sample = daemon.now();
        let mut next_due_ns: Option<u64> = None;

        for item in items {
            if let Some((_, due_ns)) = self.attempts.get(&item.outbox_id)
                && now_sample.monotonic_ns < *due_ns
            {
                next_due_ns = Some(next_due_ns.map_or(*due_ns, |cur| cur.min(*due_ns)));
                continue;
            }
            let lease_id = item.lease_id.clone();
            let Ok(Some(lease)) = daemon.ledger_urgent_read(move |w| w.gce_lease(&lease_id)).await
            else {
                continue;
            };
            let outcome = self
                .try_stop_lease(daemon, &lease, &item.request_uuid)
                .await;
            let after_sample = daemon.now();
            match outcome {
                StopOutcome::Done => {
                    self.attempts.remove(&item.outbox_id);
                }
                StopOutcome::RetryLater => {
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
                            w.record_gce_delete_attempt(
                                oid,
                                "FAILED",
                                Some("delete/absence or create outcome unconfirmed"),
                                after_sample.wall_s,
                            )
                        })
                        .await;
                    let due_ns = after_sample
                        .monotonic_ns
                        .saturating_add(wait_s.saturating_mul(1_000_000_000));
                    self.attempts.insert(oid, (tries, due_ns));
                    next_due_ns = Some(next_due_ns.map_or(due_ns, |cur| cur.min(due_ns)));
                }
            }
        }

        let end_mono = daemon.now().monotonic_ns;
        next_due_ns.map(|due| Duration::from_nanos(due.saturating_sub(end_mono).max(1_000_000)))
    }

    async fn try_stop_lease(
        &self,
        daemon: &DaemonHandle,
        lease: &GceLeaseRecord,
        request_uuid: &str,
    ) -> StopOutcome {
        let Ok(target) = resolve_auth_target(daemon, lease).await else {
            return StopOutcome::RetryLater;
        };
        let Ok(bearer) = self.auth.bearer_token(&target).await else {
            return StopOutcome::RetryLater;
        };

        // P0.1: NEVER confirm release or settle while create outcome can still produce a VM.
        let mut create_outcome = lease.create_outcome;
        match create_outcome {
            GceCreateOutcome::Unsent | GceCreateOutcome::Refused => return StopOutcome::Done,
            GceCreateOutcome::Dispatched => {
                if self.shared.contains_in_flight(&lease.lease_id) {
                    return StopOutcome::RetryLater;
                }
                // Post-crash recovery: look up any insert operation for this instance name.
                if let Ok(ops) = self
                    .client
                    .list_insert_operations(
                        &bearer,
                        &lease.project_id,
                        &lease.zone,
                        &lease.instance_name,
                    )
                    .await
                {
                    let now = daemon.now().wall_s;
                    let id = lease.lease_id.clone();
                    if let Some(op) = select_matching_insert_op(ops, &lease.request_uuid) {
                        match op.state {
                            GceOperationState::Pending => {
                                let name = op.name;
                                let _ = daemon
                                    .ledger(move |w| w.record_gce_create_accepted(&id, &name, now))
                                    .await;
                            }
                            GceOperationState::DoneError { message } => {
                                let _ = daemon
                                    .ledger(move |w| {
                                        w.record_gce_create_refusal(&id, &message, now)
                                    })
                                    .await;
                                return StopOutcome::Done;
                            }
                            GceOperationState::DoneOk => {
                                let _ = daemon
                                    .ledger(move |w| w.record_gce_create_op_succeeded(&id, now))
                                    .await;
                            }
                        }
                    } else {
                        let _ = daemon
                            .ledger(move |w| {
                                w.record_gce_create_ambiguous(
                                    &id,
                                    "post-crash stop: no matching insert op found yet",
                                    now,
                                )
                            })
                            .await;
                    }
                }
                return StopOutcome::RetryLater;
            }
            GceCreateOutcome::OperationPending => {
                let Some(op_name) = &lease.create_operation_name else {
                    let id = lease.lease_id.clone();
                    let now = daemon.now().wall_s;
                    let _ = daemon
                        .ledger(move |w| {
                            w.record_gce_reconciliation_hold(
                                &id,
                                "OPERATION_PENDING lease missing create_operation_name",
                                now,
                            )
                        })
                        .await;
                    return StopOutcome::RetryLater;
                };
                match self
                    .client
                    .get_zone_operation(&bearer, &lease.project_id, &lease.zone, op_name)
                    .await
                {
                    Ok(GceOperationState::Pending) => {
                        let id = lease.lease_id.clone();
                        let _ = daemon
                            .ledger(move |w| w.reset_gce_absence_observations(&id))
                            .await;
                        return StopOutcome::RetryLater;
                    }
                    Ok(GceOperationState::DoneError { message }) => {
                        let id = lease.lease_id.clone();
                        let now = daemon.now().wall_s;
                        let _ = daemon
                            .ledger(move |w| w.record_gce_create_refusal(&id, &message, now))
                            .await;
                        return StopOutcome::Done;
                    }
                    Ok(GceOperationState::DoneOk) => {
                        let id = lease.lease_id.clone();
                        let now = daemon.now().wall_s;
                        let _ = daemon
                            .ledger(move |w| w.record_gce_create_op_succeeded(&id, now))
                            .await;
                        create_outcome = GceCreateOutcome::Succeeded;
                    }
                    Err(_) => return StopOutcome::RetryLater,
                }
            }
            GceCreateOutcome::Ambiguous => {
                let ops = match self
                    .client
                    .list_insert_operations(
                        &bearer,
                        &lease.project_id,
                        &lease.zone,
                        &lease.instance_name,
                    )
                    .await
                {
                    Ok(ops) => ops,
                    Err(_) => return StopOutcome::RetryLater,
                };
                if let Some(op) = select_matching_insert_op(ops, &lease.request_uuid) {
                    let id = lease.lease_id.clone();
                    let now = daemon.now().wall_s;
                    match op.state {
                        GceOperationState::Pending => {
                            let name = op.name;
                            let _ = daemon
                                .ledger(move |w| w.record_gce_create_accepted(&id, &name, now))
                                .await;
                            return StopOutcome::RetryLater;
                        }
                        GceOperationState::DoneError { message } => {
                            let _ = daemon
                                .ledger(move |w| w.record_gce_create_refusal(&id, &message, now))
                                .await;
                            return StopOutcome::Done;
                        }
                        GceOperationState::DoneOk => {
                            let _ = daemon
                                .ledger(move |w| w.record_gce_create_op_succeeded(&id, now))
                                .await;
                            create_outcome = GceCreateOutcome::Succeeded;
                        }
                    }
                }
            }
            GceCreateOutcome::Succeeded => {}
        }

        // Check instance existence & strict ownership before deleting.
        let before = self
            .client
            .get_instance(&bearer, &lease.project_id, &lease.zone, &lease.instance_name)
            .await;
        match before {
            Ok(Some(inst)) => {
                let id = lease.lease_id.clone();
                let _ = daemon
                    .ledger(move |w| w.reset_gce_absence_observations(&id))
                    .await;
                let Some(observed_nid) = valid_numeric_id(inst.numeric_id.as_deref()) else {
                    warn!(lease_id = %lease.lease_id, "GCE instance missing valid numeric ID; refusing blind delete");
                    let id = lease.lease_id.clone();
                    let now = daemon.now().wall_s;
                    let _ = daemon
                        .ledger(move |w| {
                            w.record_gce_reconciliation_hold(
                                &id,
                                "instance missing valid numeric ID during stop; manual inspection required",
                                now,
                            )
                        })
                        .await;
                    return StopOutcome::RetryLater;
                };
                let id_ok = lease
                    .numeric_instance_id
                    .as_deref()
                    .is_none_or(|expected| observed_nid == expected);
                if !inst.is_owned_by(&lease.lease_id, &lease.build_id) || !id_ok {
                    warn!(lease_id = %lease.lease_id, "GCE ownership mismatch; refusing blind delete");
                    let id = lease.lease_id.clone();
                    let now = daemon.now().wall_s;
                    let _ = daemon
                        .ledger(move |w| {
                            w.record_gce_reconciliation_hold(
                                &id,
                                "instance ownership/ID mismatch during stop; manual inspection required",
                                now,
                            )
                        })
                        .await;
                    return StopOutcome::RetryLater;
                }
                if lease.numeric_instance_id.is_none() {
                    let id = lease.lease_id.clone();
                    let nid = observed_nid.to_string();
                    if daemon
                        .ledger(move |w| w.record_gce_numeric_id(&id, &nid))
                        .await
                        .is_err()
                    {
                        return StopOutcome::RetryLater;
                    }
                }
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
                    Err(_) => return StopOutcome::RetryLater,
                }
            }
            Ok(None) => {}
            Err(_) => return StopOutcome::RetryLater,
        }

        // Shared complete paginated absence check.
        let Ok(true) = confirm_complete_absence(&self.client, &bearer, lease).await else {
            let id = lease.lease_id.clone();
            let _ = daemon
                .ledger(move |w| w.reset_gce_absence_observations(&id))
                .await;
            return StopOutcome::RetryLater;
        };

        let now = daemon.now().wall_s;
        if create_outcome == GceCreateOutcome::Ambiguous {
            let id = lease.lease_id.clone();
            let Ok((checks, _first)) = daemon
                .ledger(move |w| w.record_gce_absence_observation(&id, now))
                .await
            else {
                return StopOutcome::RetryLater;
            };
            let last_attempt = lease
                .last_create_attempt_wall_s
                .unwrap_or(lease.created_wall_s);
            if checks < 2 || now.saturating_sub(last_attempt) < self.shared.ambiguous_quiet_s {
                return StopOutcome::RetryLater;
            }
        }

        let min_quiet = self.shared.ambiguous_quiet_s;
        let id = lease.lease_id.clone();
        if daemon
            .ledger(move |w| w.record_gce_release_confirmed(&id, now, min_quiet))
            .await
            .is_err()
        {
            return StopOutcome::RetryLater;
        }
        let cost = estimate_gce_cost_uusd(lease, now);
        let id = lease.lease_id.clone();
        let _ = daemon
            .ledger(move |w| w.settle_gce_lease(&id, cost, now))
            .await;
        StopOutcome::Done
    }
}

pub async fn run_gce_orchestrator(
    daemon: DaemonHandle,
    orchestrator: GceOrchestrator,
    mut shutdown: watch::Receiver<bool>,
) {
    let _exit_guard = GceWorkerExitGuard::new(daemon.clone());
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
    let _exit_guard = GceWorkerExitGuard::new(daemon.clone());
    let notify = daemon.gce_stop_notifier();
    let mut next_wait = STOP_IDLE_INTERVAL;
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    info!("GCE stop worker shutting down cleanly");
                    return;
                }
            }
            _ = notify.notified() => {
                next_wait = worker
                    .step(&daemon)
                    .await
                    .map_or(STOP_IDLE_INTERVAL, |d| d.min(STOP_IDLE_INTERVAL));
            }
            _ = tokio::time::sleep(next_wait) => {
                next_wait = worker
                    .step(&daemon)
                    .await
                    .map_or(STOP_IDLE_INTERVAL, |d| d.min(STOP_IDLE_INTERVAL));
            }
        }
    }
}

#[cfg(test)]
#[path = "gce_worker_tests.rs"]
mod tests;
