//! IPC v4: the public requests, their trust tiers, and the commands that only the daemon makes.
//!
//! The wire formats are those of v3: JSON lines (Swift) and postcard (Rust). postcard is
//! positional, so these types use plain externally tagged serde. Do not add `tag`, `untagged`,
//! `flatten` or `skip_serializing_if`. Add a new enum variant only at the end.
//!
//! The v3 types in the crate root stay in use until the daemon and its clients change over.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use ultra_domain::{
    GceAdmissionDecision, GceBuildSpec, GceLeaseState, HardwareCatalogEntry, LaneKind, LeaseState,
    MicroUsd, MilliCu, RuntimeAdmissionDecision, Seconds, SleepPolicy, WorkloadProfile,
};

use crate::{
    CockpitSnapshot, ColabAuth, ColabCheck, GateStatus, KillOutcome, PublicSnapshot, SearchHitView,
};

pub const PROTOCOL_VERSION_V4: u32 = 4;

/// Job label marking a zero-attach G3 unattended idle-cutoff probe lease.
pub const G3_IDLE_CUTOFF_JOB_LABEL: &str = "g3-idle-cutoff-probe";

/// Trust tier of a public request. The daemon selects its checks from the tier.
///
/// Tier 4 is not in this enum: see [`InternalDaemonCommand`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IpcTier {
    /// Tier 1. Stop and disconnect. An approval step must never delay these requests.
    EmergencyStop,
    /// Tier 2. The envelope must carry a [`HumanAuthProof`] for the exact request.
    HumanGated,
    /// Tier 3. Changes state or calls a provider. For a trusted local client only.
    SignedClient,
    /// Tier 3. Reads only.
    ReadOnly,
}

/// Claim that a person approved one exact request with Touch ID or the login password.
///
/// These fields are not signed, so they prove nothing alone. The daemon must check the caller,
/// the nonce, the age, and `canonical_request_sha256` against
/// [`PublicIpcRequest::canonical_request_hash`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HumanAuthProof {
    pub policy_nonce: String,
    pub canonical_request_sha256: String,
    pub authenticated_wall_s: i64,
    pub biometry_or_passcode: String,
}

/// One public request on the private Unix-domain socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicIpcEnvelope {
    pub protocol_version: u32,
    pub idempotency_key: String,
    pub caller: String,
    pub human_auth: Option<HumanAuthProof>,
    pub request: PublicIpcRequest,
}

/// Every request that a client can send.
///
/// Gate records, release confirmation, settlement and safety-ledger balance entry are not here.
/// The daemon makes them from its own evidence: see [`InternalDaemonCommand`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PublicIpcRequest {
    // Tier 1: emergency stop.
    StopSelected {
        lease_ids: Vec<String>,
        reason: String,
    },
    /// The list is the set that the operator confirmed, so a new lease is not stopped by surprise.
    StopAllConfirmed {
        expected_lease_ids: Vec<String>,
        reason: String,
    },
    Disconnect {
        lease_id: String,
        connection_id: Option<String>,
    },

    // Tier 2: human-gated.
    ApproveRuntime(RuntimeApprovalRequest),
    ApproveCalibration(CalibrationApprovalRequest),
    StartCalibration {
        approval_id: String,
        profile_id: String,
        ttl_s: Seconds,
        diagnostic_sha256: String,
    },
    ClearReconciliation {
        note: String,
    },
    ConfirmAmbiguousAbsent {
        lease_id: String,
        note: String,
    },
    ClearUnresolvedHold {
        settlement_id: String,
        note: String,
    },
    UpsertAccount(AccountUpsertRequest),

    // Tier 3: signed client.
    RequestRuntime(RuntimeLeaseRequest),
    ConnectRuntime {
        lease_id: String,
    },
    SetActiveAgyAccount {
        profile_id: String,
    },
    RecordGcpSpend {
        account_id: Option<String>,
        owner_id: String,
        project_id: String,
        route: String,
        cost_uusd: MicroUsd,
    },
    RecordFlowUsage {
        owner_id: String,
        video_delta: i64,
        music_delta: i64,
        note: String,
    },
    TriggerReconcile,
    SyncTelemetry,
    SyncTelemetryWait,
    RefreshColab,
    RefreshColabAccount {
        profile_id: String,
    },

    // Tier 3: read-only.
    Ping,
    GetSnapshot,
    Subscribe {
        since_seq: u64,
    },
    RunDoctor,
    RunLocalProbes,
    RunGateVerifiers {
        profile_id: String,
        gates: Vec<String>,
    },
    Search {
        query: String,
        limit: usize,
    },

    // Release 2.1 (GCE Phase 1): append-only variants (postcard is positional!).
    ApproveGceBuild(GceApprovalRequest),
    RequestGceBuild(GceLeaseRequest),
    StopGceBuilds {
        lease_ids: Vec<String>,
        reason: String,
    },
    GetGceStatus,
}

impl PublicIpcRequest {
    /// The match has no wildcard: a new request does not compile without a tier.
    pub const fn tier(&self) -> IpcTier {
        match self {
            Self::StopSelected { .. }
            | Self::StopAllConfirmed { .. }
            | Self::Disconnect { .. }
            | Self::StopGceBuilds { .. } => IpcTier::EmergencyStop,
            Self::ApproveRuntime(_)
            | Self::ApproveCalibration(_)
            | Self::StartCalibration { .. }
            | Self::ClearReconciliation { .. }
            | Self::ConfirmAmbiguousAbsent { .. }
            | Self::ClearUnresolvedHold { .. }
            | Self::UpsertAccount(_)
            | Self::ApproveGceBuild(_) => IpcTier::HumanGated,
            Self::RequestRuntime(_)
            | Self::ConnectRuntime { .. }
            | Self::SetActiveAgyAccount { .. }
            | Self::RecordGcpSpend { .. }
            | Self::RecordFlowUsage { .. }
            | Self::TriggerReconcile
            | Self::SyncTelemetry
            | Self::SyncTelemetryWait
            | Self::RefreshColab
            | Self::RefreshColabAccount { .. }
            // The probes start programs and record gate results.
            | Self::RunLocalProbes
            | Self::RunGateVerifiers { .. }
            | Self::RequestGceBuild(_) => IpcTier::SignedClient,
            Self::Ping
            | Self::GetSnapshot
            | Self::Subscribe { .. }
            | Self::RunDoctor
            | Self::Search { .. }
            | Self::GetGceStatus => IpcTier::ReadOnly,
        }
    }

    /// SHA-256, in lowercase hex, of the canonical JSON of this request.
    ///
    /// Canonical JSON is the serde JSON form with object keys in byte order, no whitespace and no
    /// members with the value `null`. `/` and non-ASCII text are not escaped. Requests contain no
    /// floating-point numbers. In Swift, `JSONEncoder` with `.sortedKeys` and
    /// `.withoutEscapingSlashes` gives these bytes, because it omits a `nil` property.
    /// Do not use `JSONSerialization` for this: its `.sortedKeys` order is not byte order.
    pub fn canonical_request_hash(&self) -> Result<String, String> {
        Ok(hex::encode(Sha256::digest(self.canonical_json()?)))
    }

    fn canonical_json(&self) -> Result<Vec<u8>, String> {
        let value = serde_json::to_value(self).map_err(|e| format!("canonical JSON error: {e}"))?;
        let mut out = Vec::new();
        write_canonical_json(&value, &mut out).map_err(|e| format!("canonical JSON error: {e}"))?;
        Ok(out)
    }
}

/// Sorts the keys here: the order of `serde_json::Map` changes with a Cargo feature
/// (`preserve_order`) that any dependency can set.
fn write_canonical_json(value: &Value, out: &mut Vec<u8>) -> serde_json::Result<()> {
    match value {
        Value::Object(map) => {
            let mut members: Vec<(&String, &Value)> =
                map.iter().filter(|(_, member)| !member.is_null()).collect();
            members.sort_unstable_by(|a, b| a.0.cmp(b.0));
            out.push(b'{');
            for (index, (key, member)) in members.into_iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, key)?;
                out.push(b':');
                write_canonical_json(member, out)?;
            }
            out.push(b'}');
        }
        Value::Array(items) => {
            out.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_canonical_json(item, out)?;
            }
            out.push(b']');
        }
        scalar => serde_json::to_writer(out, scalar)?,
    }
    Ok(())
}

/// One-time approval for a production runtime, within these limits.
///
/// `hardware_key` is the exact provider text, so hardware that this build does not know stays
/// representable. The daemon reads the verified Google subject from the profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeApprovalRequest {
    pub profile_id: String,
    pub owner_id: String,
    pub hardware_key: String,
    pub workload: WorkloadProfile,
    pub sleep_policy: SleepPolicy,
    pub max_ttl_s: Seconds,
    pub max_reservation_mcu: MilliCu,
    pub expires_wall_s: i64,
}

/// One-time approval for one calibration run of one diagnostic program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationApprovalRequest {
    pub profile_id: String,
    pub owner_id: String,
    pub hardware_key: String,
    pub diagnostic_sha256: String,
    pub max_ttl_s: Seconds,
    pub max_reservation_mcu: MilliCu,
    pub expires_wall_s: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeLeaseRequest {
    pub profile_id: String,
    pub owner_id: String,
    pub hardware_key: String,
    pub workload: WorkloadProfile,
    pub sleep_policy: SleepPolicy,
    pub ttl_s: Seconds,
    pub tail_s: Option<Seconds>,
    pub job_label: String,
    pub approval_id: Option<String>,
    pub replacing_lease_id: Option<String>,
}

/// Account settings. Holds the names of credential stores, never a credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountUpsertRequest {
    pub profile_id: String,
    pub alias: String,
    pub short_code: String,
    pub colab_auth: ColabAuth,
    pub keychain_service: String,
    pub keychain_account: String,
    pub gcp_project_id: Option<String>,
    pub bq_billing_table: Option<String>,
    pub gcloud_config: Option<String>,
    pub adc_credentials_path: Option<String>,
    pub enabled: bool,
}

/// One row of the hardware catalogue, as a client sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareCatalogItemView {
    /// Exact provider text, such as `VARIANT_GPU/L4/SHAPE_STANDARD`.
    pub hardware_key: String,
    pub lane: Option<LaneKind>,
    pub eligible: bool,
    pub allocatable: bool,
    pub calibrated_rate_mcu_h: Option<MilliCu>,
    pub observed_vram_mb: Option<u64>,
    pub rate_observed_wall_s: Option<i64>,
}

impl From<&HardwareCatalogEntry> for HardwareCatalogItemView {
    fn from(entry: &HardwareCatalogEntry) -> Self {
        Self {
            hardware_key: entry.spec_key.canonical_key(),
            lane: entry.lane,
            eligible: entry.eligible,
            allocatable: entry.allocatable,
            calibrated_rate_mcu_h: entry.calibrated_rate_mcu_h,
            observed_vram_mb: entry.observed_vram_mb,
            rate_observed_wall_s: entry.rate_observed_wall_s,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalKind {
    Runtime,
    Calibration,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalSummaryView {
    pub approval_id: String,
    pub kind: ApprovalKind,
    pub profile_id: String,
    pub owner_id: String,
    pub hardware_key: String,
    pub max_ttl_s: Seconds,
    pub max_reservation_mcu: MilliCu,
    pub expires_wall_s: i64,
    pub consumed_by_lease_id: Option<String>,
    #[serde(default)]
    pub diagnostic_sha256: Option<String>,
}

/// Local connection data only: a loopback URL and a short-lived local session ID.
///
/// Never add an upstream Google proxy token or proxy URL: the loopback proxy of the daemon holds
/// them. `local_session_id` is the `connection_id` of [`PublicIpcRequest::Disconnect`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeConnectionView {
    pub loopback_url: String,
    pub local_session_id: String,
}

/// The six stop stages, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum StopStage {
    /// The operator command reached the daemon.
    StopRequested,
    /// The ledger holds the named target, and an unsent create is cancelled.
    StopRecorded,
    /// The provider accepted the delete request.
    ProviderAccepted,
    /// The runtime is absent by name and from a complete list.
    RemovalConfirmed,
    /// The account was read after the settlement cooldown.
    PostCooldownObserved,
    /// The settlement record gives the settled and unresolved amounts.
    SettlementResolved,
}

impl StopStage {
    pub const ALL: [Self; 6] = [
        Self::StopRequested,
        Self::StopRecorded,
        Self::ProviderAccepted,
        Self::RemovalConfirmed,
        Self::PostCooldownObserved,
        Self::SettlementResolved,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopStageEventView {
    pub stage: StopStage,
    pub wall_s: i64,
}

/// Progress of one stop. A stage without evidence has no event: do not infer it from a later one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopTimelineView {
    pub lease_id: String,
    /// Reached stages, in order.
    pub events: Vec<StopStageEventView>,
    /// The delete returned `404`, so removal needs the other evidence.
    pub provider_acceptance_not_observed: bool,
    pub attempts: u32,
    pub manual_action_required: bool,
    pub cooldown_remaining_s: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettlementRecordView {
    pub settlement_id: String,
    pub lease_id: String,
    pub profile_id: String,
    pub owner_id: String,
    pub reserved_mcu: MilliCu,
    pub estimated_mcu: MilliCu,
    /// Balance decrease of the settlement window. `None` until it is read.
    pub observed_delta_mcu: Option<MilliCu>,
    pub settled_mcu: MilliCu,
    pub unresolved_mcu: MilliCu,
    pub unattributed_mcu: MilliCu,
    pub resolved_wall_s: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerMonthlyUsageView {
    pub owner_id: String,
    /// `YYYY-MM`.
    pub month: String,
    pub colab_settled_mcu: MilliCu,
    pub colab_reserved_mcu: MilliCu,
    pub colab_unresolved_mcu: MilliCu,
    pub colab_limit_mcu: MilliCu,
    pub colab_remaining_mcu: MilliCu,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeLeaseV4View {
    pub lease_id: String,
    pub profile_id: String,
    pub owner_id: String,
    /// `None` for hardware without a known lane.
    pub lane: Option<LaneKind>,
    pub hardware_key: String,
    pub workload: WorkloadProfile,
    pub state: LeaseState,
    pub sleep_policy: SleepPolicy,
    pub rate_max_mcu_h: MilliCu,
    pub reserved_mcu: MilliCu,
    pub ttl_s: Seconds,
    pub tail_s: Seconds,
    pub created_wall_s: i64,
    pub deadline_wall_s: Option<i64>,
    pub stop_requested_wall_s: Option<i64>,
    pub release_confirmed_wall_s: Option<i64>,
    pub quarantined: bool,
    pub verified_subject_id: Option<String>,
    pub runtime_id: Option<String>,
    pub image_version: Option<String>,
    pub job_label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublicIpcResponse {
    pub protocol_version: u32,
    pub ok: bool,
    pub idempotency_key: String,
    pub payload: PublicIpcPayload,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PublicIpcPayload {
    Pong {
        daemon_pid: u32,
        daemon_instance_id: u64,
        ledger_version: i64,
        protocol_version: u32,
    },
    /// The full snapshot, for the private socket only.
    Snapshot(Arc<CockpitSnapshot>),
    /// The allowlisted snapshot, for loopback HTTP.
    PublicSnapshot(Box<PublicSnapshot>),
    ApprovalIssued(ApprovalSummaryView),
    RuntimeAdmitted {
        lease_id: String,
        decision: RuntimeAdmissionDecision,
    },
    RuntimeRejected {
        decision: RuntimeAdmissionDecision,
    },
    StopAccepted {
        outcome: KillOutcome,
        affected_lease_ids: Vec<String>,
        outbox_ids: Vec<i64>,
    },
    ConnectionReady(RuntimeConnectionView),
    SearchResults(Vec<SearchHitView>),
    Ack {
        message: String,
    },
    Error {
        code: String,
        message: String,
    },

    // Release 2.1 (GCE Phase 1): append-only payloads (postcard is positional!).
    GceApprovalIssued(GceApprovalSummaryView),
    GceBuildAdmitted {
        lease_id: String,
        decision: GceAdmissionDecision,
    },
    GceBuildRejected {
        decision: GceAdmissionDecision,
    },
    GceStatus(GceStatusView),
}

// ---------------------------------------------------------------------------
// GCE Phase 1 IPC v4 payloads (dedicated GetGceStatus avoids CockpitSnapshot drift)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GceApprovalRequest {
    pub spec: GceBuildSpec,
    pub max_ttl_s: Seconds,
    pub max_reservation_uusd: MicroUsd,
    pub expires_wall_s: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GceLeaseRequest {
    pub spec: GceBuildSpec,
    pub ttl_s: Seconds,
    pub tail_s: Option<Seconds>,
    pub approval_id: String,
    pub build_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GceApprovalSummaryView {
    pub approval_id: String,
    pub profile_id: String,
    pub owner_id: String,
    pub project_id: String,
    pub zone: String,
    pub machine_type: String,
    pub bundle_sha256: String,
    pub bootstrap_sha256: String,
    pub max_ttl_s: Seconds,
    pub max_reservation_uusd: MicroUsd,
    pub expires_wall_s: i64,
    pub consumed_by_lease_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GceLeaseView {
    pub lease_id: String,
    pub profile_id: String,
    pub owner_id: String,
    pub build_id: String,
    pub instance_name: String,
    pub numeric_instance_id: Option<String>,
    pub project_id: String,
    pub zone: String,
    pub machine_type: String,
    pub disk_size_gb: u32,
    pub state: GceLeaseState,
    pub sleep_policy: SleepPolicy,
    pub hourly_rate_uusd: MicroUsd,
    pub reserved_uusd: MicroUsd,
    pub settled_uusd: Option<MicroUsd>,
    pub ttl_s: Seconds,
    pub tail_s: Seconds,
    pub created_wall_s: i64,
    pub deadline_wall_s: Option<i64>,
    pub stop_requested_wall_s: Option<i64>,
    pub release_confirmed_wall_s: Option<i64>,
    pub output_manifest_uri: String,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GceStatusView {
    pub gce_leases: Vec<GceLeaseView>,
    pub pending_gce_approvals: Vec<GceApprovalSummaryView>,
    pub open_count: usize,
}

/// State of one provider create or delete request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderOperationState {
    Intent,
    Sent,
    Accepted,
    Succeeded,
    Failed,
    Ambiguous,
}

/// Tier 4: state changes that the daemon makes from its own evidence.
///
/// This type has no `Deserialize`, so no socket or HTTP byte stream can produce one. The check
/// below stops the build if someone derives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InternalDaemonCommand {
    RecordGateEvidence {
        profile_id: Option<String>,
        gate_id: String,
        status: GateStatus,
        evidence_summary: String,
        detail: String,
        evidence_sha256: Option<String>,
        observed_wall_s: i64,
        expires_wall_s: Option<i64>,
    },
    ConfirmRelease {
        lease_id: String,
        confirmed_wall_s: i64,
    },
    FinalizeSettlement {
        lease_id: String,
    },
    RecordVerifiedColabCheck {
        profile_id: String,
        check: Box<ColabCheck>,
    },
    RecordOperationReceipt {
        lease_id: String,
        request_id: String,
        runtime_id: String,
        operation_name: Option<String>,
        state: ProviderOperationState,
        observed_wall_s: i64,
    },
    RecordRuntimeObserved {
        lease_id: String,
        runtime_id: String,
        present: bool,
        reported_hardware_key: Option<String>,
        image_version: Option<String>,
        observed_wall_s: i64,
    },
    MarkAmbiguousCreate {
        lease_id: String,
        request_id: String,
        runtime_id: String,
        observed_wall_s: i64,
    },
}

// Compile-time proof that `InternalDaemonCommand` is not deserializable. If it were, both impls
// would apply, and the type parameter `_` below could not be inferred.
const _: fn() = || {
    trait AmbiguousIfDeserialize<A> {
        fn probe() {}
    }
    struct Implemented;
    impl<T: ?Sized> AmbiguousIfDeserialize<()> for T {}
    impl<T: serde::de::DeserializeOwned> AmbiguousIfDeserialize<Implemented> for T {}
    let _ = <InternalDaemonCommand as AmbiguousIfDeserialize<_>>::probe;
};

#[cfg(test)]
mod tests;
