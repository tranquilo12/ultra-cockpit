//! Pure domain model and admission proof for Phase 1 GCE Standard builder VMs.
//!
//! Zero I/O, HTTP, SQL, or wall clocks. Reuses [`evaluate_gcp_admission`] so the existing
//! `GceSpotForbidden`, hourly stop breaker (`$0.50`), monthly active ceiling (`$36.00`),
//! and owner GCP budgets apply unchanged.

use serde::{Deserialize, Serialize};

use crate::admission::{AdmissionPolicy, GcpAdmissionInput, GcpBlockReason, evaluate_gcp_admission};
use crate::lease::SleepPolicy;
use crate::units::{MicroUsd, Seconds, UnitError};

/// Single approved Phase 1 GCE machine type.
pub const PHASE1_GCE_MACHINE_TYPE: &str = "e2-standard-8";
/// Conservative Standard hourly compute rate upper bound ($0.30/h).
pub const PHASE1_GCE_HOURLY_COMPUTE_UUSD: i64 = 300_000;
/// Conservative persistent-disk hourly rate per GB ($0.00025/GB/h).
pub const PHASE1_GCE_DISK_GB_HOURLY_UUSD: i64 = 250;
/// Minimum Phase 1 build VM lifetime (30 s, matching GCE maxRunDuration).
pub const PHASE1_GCE_MIN_TTL_S: u64 = 30;
/// Google Compute Engine minimum billable duration (60 s floor for reservation & settlement).
pub const PHASE1_GCE_MIN_BILLABLE_S: u64 = 60;
/// Maximum Phase 1 build VM lifetime (60 min).
pub const PHASE1_GCE_MAX_TTL_S: u64 = 3_600;
/// Default teardown tail margin (5 min).
pub const PHASE1_GCE_DEFAULT_TAIL_S: u64 = 300;
/// Minimum allowed boot disk size in GB.
pub const PHASE1_GCE_MIN_DISK_GB: u32 = 20;
/// Maximum allowed boot disk size in GB.
pub const PHASE1_GCE_MAX_DISK_GB: u32 = 100;
/// Maximum concurrent GCE build VMs allowed in Phase 1.
pub const PHASE1_GCE_MAX_CONCURRENT: usize = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GceProvisioningModel {
    Standard,
    Spot,
}

impl GceProvisioningModel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "STANDARD",
            Self::Spot => "SPOT",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "STANDARD" | "Standard" => Some(Self::Standard),
            "SPOT" | "Spot" => Some(Self::Spot),
            _ => None,
        }
    }
}

/// Monotone lifecycle state machine for one GCE builder VM lease.
///
/// ```text
/// RESERVED -> STARTING -> (RUNNING | UNKNOWN | STOP_REQUESTED | VOIDED)
/// RUNNING  -> (UNKNOWN | STOP_REQUESTED | RELEASE_CONFIRMED)
/// UNKNOWN  -> (RUNNING | STOP_REQUESTED | RELEASE_CONFIRMED)
/// STOP_REQUESTED -> (UNKNOWN | RELEASE_CONFIRMED)
/// RELEASE_CONFIRMED -> SETTLED
/// RESERVED | STARTING -> VOIDED (only when create was unsent or definitely refused)
/// ```
///
/// `Unknown` is intentionally non-terminal so reconciliation always resolves it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GceLeaseState {
    Reserved,
    Starting,
    Running,
    Unknown,
    StopRequested,
    ReleaseConfirmed,
    Settled,
    Voided,
}

/// Durable outcome of the single `instances.insert` call for a GCE lease.
/// Prevents `Stop All` or absence checks from settling a lease while creation
/// can still complete on GCP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GceCreateOutcome {
    Unsent,
    Dispatched,
    OperationPending,
    Succeeded,
    Refused,
    Ambiguous,
}

impl GceCreateOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unsent => "UNSENT",
            Self::Dispatched => "DISPATCHED",
            Self::OperationPending => "OPERATION_PENDING",
            Self::Succeeded => "SUCCEEDED",
            Self::Refused => "REFUSED",
            Self::Ambiguous => "AMBIGUOUS",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "UNSENT" => Some(Self::Unsent),
            "DISPATCHED" => Some(Self::Dispatched),
            "OPERATION_PENDING" => Some(Self::OperationPending),
            "SUCCEEDED" => Some(Self::Succeeded),
            "REFUSED" => Some(Self::Refused),
            "AMBIGUOUS" => Some(Self::Ambiguous),
            _ => None,
        }
    }

    pub const fn blocks_release_confirmation(self) -> bool {
        matches!(self, Self::Dispatched | Self::OperationPending)
    }
}

impl GceLeaseState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reserved => "RESERVED",
            Self::Starting => "STARTING",
            Self::Running => "RUNNING",
            Self::Unknown => "UNKNOWN",
            Self::StopRequested => "STOP_REQUESTED",
            Self::ReleaseConfirmed => "RELEASE_CONFIRMED",
            Self::Settled => "SETTLED",
            Self::Voided => "VOIDED",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Reserved => "RESERVED",
            Self::Starting => "STARTING",
            Self::Running => "RUNNING",
            Self::Unknown => "UNKNOWN",
            Self::StopRequested => "STOPPING",
            Self::ReleaseConfirmed => "REL_CONF",
            Self::Settled => "SETTLED",
            Self::Voided => "VOIDED",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "RESERVED" => Some(Self::Reserved),
            "STARTING" => Some(Self::Starting),
            "RUNNING" => Some(Self::Running),
            "UNKNOWN" => Some(Self::Unknown),
            "STOP_REQUESTED" => Some(Self::StopRequested),
            "RELEASE_CONFIRMED" => Some(Self::ReleaseConfirmed),
            "SETTLED" => Some(Self::Settled),
            "VOIDED" => Some(Self::Voided),
            _ => None,
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Settled | Self::Voided)
    }

    pub const fn holds_reservation(self) -> bool {
        !self.is_terminal()
    }

    pub const fn occupies_slot(self) -> bool {
        !self.is_terminal()
    }

    pub const fn blocks_new_admission(self) -> bool {
        matches!(self, Self::Unknown | Self::StopRequested)
    }

    pub const fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Reserved, Self::Starting)
                | (Self::Reserved, Self::StopRequested)
                | (Self::Reserved, Self::Voided)
                | (Self::Starting, Self::Running)
                | (Self::Starting, Self::Unknown)
                | (Self::Starting, Self::StopRequested)
                | (Self::Starting, Self::ReleaseConfirmed)
                | (Self::Starting, Self::Voided)
                | (Self::Running, Self::Unknown)
                | (Self::Running, Self::StopRequested)
                | (Self::Running, Self::ReleaseConfirmed)
                | (Self::Unknown, Self::Running)
                | (Self::Unknown, Self::StopRequested)
                | (Self::Unknown, Self::ReleaseConfirmed)
                | (Self::StopRequested, Self::Unknown)
                | (Self::StopRequested, Self::ReleaseConfirmed)
                | (Self::ReleaseConfirmed, Self::Settled)
        )
    }
}

/// Anti-bypass guard for `VOIDED`: allowed only when no VM can exist.
pub const fn can_gce_transition_to_voided(
    from: GceLeaseState,
    create_sent: bool,
    proven_non_creating_refusal: bool,
) -> bool {
    from.can_transition_to(GceLeaseState::Voided) && (!create_sent || proven_non_creating_refusal)
}

/// Transition guard enforcing the permanent stop latch and `VOIDED` anti-bypass rule.
pub const fn can_gce_transition_with_latch(
    from: GceLeaseState,
    to: GceLeaseState,
    stop_requested_wall_s: Option<i64>,
    create_sent: bool,
) -> bool {
    match to {
        GceLeaseState::Voided => can_gce_transition_to_voided(from, create_sent, false),
        GceLeaseState::Starting | GceLeaseState::Running if stop_requested_wall_s.is_some() => {
            false
        }
        _ => from.can_transition_to(to),
    }
}

/// Complete approval-bound build specification (P0.6: startup-script hash alone is insufficient).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GceBuildSpec {
    pub profile_id: String,
    pub owner_id: String,
    pub project_id: String,
    pub zone: String,
    pub machine_type: String,
    pub provisioning_model: GceProvisioningModel,
    pub disk_size_gb: u32,
    pub vm_image: String,
    pub service_account: String,
    pub network: String,
    pub bootstrap_sha256: String,
    pub bundle_gcs_uri: String,
    pub bundle_generation: String,
    pub bundle_sha256: String,
    pub output_gcs_prefix: String,
    pub sleep_policy: SleepPolicy,
}

/// Exact conservative hourly rate in integer uUSD for the approved machine type + boot disk.
pub fn checked_gce_hourly_rate_uusd(
    machine_type: &str,
    disk_size_gb: u32,
) -> Result<MicroUsd, UnitError> {
    if machine_type != PHASE1_GCE_MACHINE_TYPE {
        return Err(UnitError::Negative(-1));
    }
    if !(PHASE1_GCE_MIN_DISK_GB..=PHASE1_GCE_MAX_DISK_GB).contains(&disk_size_gb) {
        return Err(UnitError::Overflow);
    }
    let disk_rate = i64::from(disk_size_gb)
        .checked_mul(PHASE1_GCE_DISK_GB_HOURLY_UUSD)
        .ok_or(UnitError::Overflow)?;
    PHASE1_GCE_HOURLY_COMPUTE_UUSD
        .checked_add(disk_rate)
        .map(MicroUsd)
        .ok_or(UnitError::Overflow)
}

/// Exact integer ceiling reservation in uUSD:
/// `ceil(hourly_uusd * (ttl_s + tail_s) / 3600)` computed in `u128`.
pub fn checked_gce_reserved_uusd(
    hourly_uusd: MicroUsd,
    ttl_s: Seconds,
    tail_s: Seconds,
) -> Result<MicroUsd, UnitError> {
    if hourly_uusd.0 <= 0 {
        return Err(UnitError::Negative(hourly_uusd.0));
    }
    if ttl_s.0 == 0 {
        return Err(UnitError::ZeroDuration);
    }
    let total_s = (ttl_s.0 as u128)
        .checked_add(tail_s.0 as u128)
        .ok_or(UnitError::Overflow)?;
    let billable_s = total_s.max(PHASE1_GCE_MIN_BILLABLE_S as u128);
    let num = (hourly_uusd.0 as u128)
        .checked_mul(billable_s)
        .ok_or(UnitError::Overflow)?;
    let ceil_uusd = num.checked_add(3_599).ok_or(UnitError::Overflow)? / 3_600;
    let as_i64 = i64::try_from(ceil_uusd).map_err(|_| UnitError::OutOfI64Range(ceil_uusd))?;
    Ok(MicroUsd(as_i64))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GceApprovalBinding {
    pub spec: GceBuildSpec,
    pub verified_subject_id: String,
    pub max_ttl_s: Seconds,
    pub max_reservation_uusd: MicroUsd,
    pub expires_wall_s: i64,
    pub consumed: bool,
    pub revoked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GceAdmissionInput {
    pub now_wall_s: i64,
    pub spec: GceBuildSpec,
    pub verified_subject_id: Option<String>,
    pub ttl_s: Seconds,
    pub tail_s: Seconds,
    pub reconciliation_pending: bool,
    pub open_gce_lease_count: usize,
    pub monthly_settled_uusd: MicroUsd,
    pub monthly_reserved_in_flight_uusd: MicroUsd,
    pub trailing_hour_spend_uusd: MicroUsd,
    pub owner_remaining_uusd: MicroUsd,
    pub approval: Option<GceApprovalBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GceAdmissionBlockReason {
    ReconciliationPending,
    ConcurrencyLimitReached {
        open_leases: usize,
        max_leases: usize,
    },
    SubjectUnverified,
    InvalidSpec {
        field: String,
    },
    UnsupportedMachineType {
        machine_type: String,
    },
    InvalidTtl {
        ttl_s: u64,
        max_ttl_s: u64,
    },
    DuplicateBuildDestination {
        build_id: String,
    },
    ApprovalMissing,
    ApprovalConsumedOrRevoked,
    ApprovalExpired {
        expires_wall_s: i64,
    },
    ApprovalMismatch {
        field: String,
    },
    ApprovalTtlExceeded {
        ttl_s: u64,
        max_ttl_s: u64,
    },
    ApprovalReservationExceeded {
        needed_uusd: MicroUsd,
        max_uusd: MicroUsd,
    },
    ArithmeticError(String),
    GcpPolicy(GcpBlockReason),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GceAdmissionDecision {
    pub allowed: bool,
    pub hourly_rate_uusd: MicroUsd,
    pub reserved_uusd: MicroUsd,
    pub projected_monthly_uusd: MicroUsd,
    pub projected_hourly_uusd: MicroUsd,
    pub reasons: Vec<GceAdmissionBlockReason>,
}

fn is_valid_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn is_valid_gcp_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_valid_gs_uri(s: &str) -> bool {
    s.starts_with("gs://") && s.len() > 6 && !s.contains(' ')
}

/// Deterministic Phase 1 admission check reusing [`evaluate_gcp_admission`].
pub fn evaluate_gce_admission(
    policy: &AdmissionPolicy,
    input: &GceAdmissionInput,
) -> GceAdmissionDecision {
    let mut reasons = Vec::new();
    let spec = &input.spec;

    if input.reconciliation_pending {
        reasons.push(GceAdmissionBlockReason::ReconciliationPending);
    }
    if input.open_gce_lease_count >= PHASE1_GCE_MAX_CONCURRENT {
        reasons.push(GceAdmissionBlockReason::ConcurrencyLimitReached {
            open_leases: input.open_gce_lease_count,
            max_leases: PHASE1_GCE_MAX_CONCURRENT,
        });
    }
    if input
        .verified_subject_id
        .as_deref()
        .is_none_or(|s| s.len() != 64)
    {
        reasons.push(GceAdmissionBlockReason::SubjectUnverified);
    }
    if !is_valid_gcp_id(&spec.project_id) {
        reasons.push(GceAdmissionBlockReason::InvalidSpec {
            field: "project_id".into(),
        });
    }
    if !is_valid_gcp_id(&spec.zone) {
        reasons.push(GceAdmissionBlockReason::InvalidSpec {
            field: "zone".into(),
        });
    }
    if !(PHASE1_GCE_MIN_DISK_GB..=PHASE1_GCE_MAX_DISK_GB).contains(&spec.disk_size_gb) {
        reasons.push(GceAdmissionBlockReason::InvalidSpec {
            field: "disk_size_gb".into(),
        });
    }
    if spec.vm_image.trim().is_empty() {
        reasons.push(GceAdmissionBlockReason::InvalidSpec {
            field: "vm_image".into(),
        });
    }
    if spec.service_account.trim().is_empty() || !spec.service_account.contains('@') {
        reasons.push(GceAdmissionBlockReason::InvalidSpec {
            field: "service_account".into(),
        });
    }
    if spec.network.trim().is_empty() {
        reasons.push(GceAdmissionBlockReason::InvalidSpec {
            field: "network".into(),
        });
    }
    if !is_valid_sha256(&spec.bootstrap_sha256) {
        reasons.push(GceAdmissionBlockReason::InvalidSpec {
            field: "bootstrap_sha256".into(),
        });
    }
    if !is_valid_gs_uri(&spec.bundle_gcs_uri) {
        reasons.push(GceAdmissionBlockReason::InvalidSpec {
            field: "bundle_gcs_uri".into(),
        });
    }
    if spec.bundle_generation.trim().is_empty()
        || !spec.bundle_generation.bytes().all(|b| b.is_ascii_digit())
    {
        reasons.push(GceAdmissionBlockReason::InvalidSpec {
            field: "bundle_generation".into(),
        });
    }
    if !is_valid_sha256(&spec.bundle_sha256) {
        reasons.push(GceAdmissionBlockReason::InvalidSpec {
            field: "bundle_sha256".into(),
        });
    }
    if !is_valid_gs_uri(&spec.output_gcs_prefix) {
        reasons.push(GceAdmissionBlockReason::InvalidSpec {
            field: "output_gcs_prefix".into(),
        });
    }
    if spec.machine_type != PHASE1_GCE_MACHINE_TYPE {
        reasons.push(GceAdmissionBlockReason::UnsupportedMachineType {
            machine_type: spec.machine_type.clone(),
        });
    }
    if input.ttl_s.0 < PHASE1_GCE_MIN_TTL_S || input.ttl_s.0 > PHASE1_GCE_MAX_TTL_S {
        reasons.push(GceAdmissionBlockReason::InvalidTtl {
            ttl_s: input.ttl_s.0,
            max_ttl_s: PHASE1_GCE_MAX_TTL_S,
        });
    }

    let hourly = match checked_gce_hourly_rate_uusd(&spec.machine_type, spec.disk_size_gb) {
        Ok(rate) => rate,
        Err(e) => {
            reasons.push(GceAdmissionBlockReason::ArithmeticError(e.to_string()));
            MicroUsd::ZERO
        }
    };
    let reserved = if hourly.0 > 0 && input.ttl_s.0 > 0 {
        match checked_gce_reserved_uusd(hourly, input.ttl_s, input.tail_s) {
            Ok(r) => r,
            Err(e) => {
                reasons.push(GceAdmissionBlockReason::ArithmeticError(e.to_string()));
                MicroUsd::ZERO
            }
        }
    } else {
        MicroUsd::ZERO
    };

    // Approval binding check across ALL spec fields.
    match &input.approval {
        None => reasons.push(GceAdmissionBlockReason::ApprovalMissing),
        Some(app) => {
            if app.consumed || app.revoked {
                reasons.push(GceAdmissionBlockReason::ApprovalConsumedOrRevoked);
            }
            if input.now_wall_s >= app.expires_wall_s {
                reasons.push(GceAdmissionBlockReason::ApprovalExpired {
                    expires_wall_s: app.expires_wall_s,
                });
            }
            if input.verified_subject_id.as_deref() != Some(app.verified_subject_id.as_str()) {
                reasons.push(GceAdmissionBlockReason::ApprovalMismatch {
                    field: "verified_subject_id".into(),
                });
            }
            if app.spec != *spec {
                reasons.push(GceAdmissionBlockReason::ApprovalMismatch {
                    field: "build_spec".into(),
                });
            }
            if input.ttl_s.0 > app.max_ttl_s.0 {
                reasons.push(GceAdmissionBlockReason::ApprovalTtlExceeded {
                    ttl_s: input.ttl_s.0,
                    max_ttl_s: app.max_ttl_s.0,
                });
            }
            if reserved > app.max_reservation_uusd {
                reasons.push(GceAdmissionBlockReason::ApprovalReservationExceeded {
                    needed_uusd: reserved,
                    max_uusd: app.max_reservation_uusd,
                });
            }
        }
    }

    // Inherit existing financial policy unchanged (GceSpotForbidden, $0.50 hourly breaker, $36 ceiling).
    let gcp_decision = evaluate_gcp_admission(
        policy,
        &GcpAdmissionInput {
            monthly_settled_uusd: input.monthly_settled_uusd,
            monthly_reserved_in_flight_uusd: input.monthly_reserved_in_flight_uusd,
            trailing_hour_spend_uusd: input.trailing_hour_spend_uusd,
            proposed_max_cost_uusd: reserved,
            owner_remaining_uusd: input.owner_remaining_uusd,
            cloud_run_gpu_enabled: false,
            gce_spot_cost_uusd: if spec.provisioning_model == GceProvisioningModel::Spot {
                reserved
            } else {
                MicroUsd::ZERO
            },
        },
    );
    for reason in gcp_decision.reasons {
        reasons.push(GceAdmissionBlockReason::GcpPolicy(reason));
    }

    GceAdmissionDecision {
        allowed: reasons.is_empty(),
        hourly_rate_uusd: hourly,
        reserved_uusd: reserved,
        projected_monthly_uusd: gcp_decision.projected_monthly_uusd,
        projected_hourly_uusd: gcp_decision.projected_hourly_uusd,
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const SUBJ: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

    fn sample_spec() -> GceBuildSpec {
        GceBuildSpec {
            profile_id: "per".into(),
            owner_id: "RedOrca".into(),
            project_id: "my-ai-searcher-1681174227601".into(),
            zone: "us-central1-a".into(),
            machine_type: PHASE1_GCE_MACHINE_TYPE.into(),
            provisioning_model: GceProvisioningModel::Standard,
            disk_size_gb: 60,
            vm_image: "projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64".into(),
            service_account: "redorca-iso-builder@my-ai-searcher-1681174227601.iam.gserviceaccount.com".into(),
            network: "global/networks/default".into(),
            bootstrap_sha256: SHA_A.into(),
            bundle_gcs_uri: "gs://my-ai-searcher-1681174227601-batch-processing/redorca/bundles/b1.tar.gz".into(),
            bundle_generation: "1700000000001".into(),
            bundle_sha256: SHA_B.into(),
            output_gcs_prefix: "gs://my-ai-searcher-1681174227601-batch-processing/redorca/builds".into(),
            sleep_policy: SleepPolicy::StopOnSleep,
        }
    }

    fn healthy_input() -> GceAdmissionInput {
        let spec = sample_spec();
        GceAdmissionInput {
            now_wall_s: 1_797_000_000,
            approval: Some(GceApprovalBinding {
                spec: spec.clone(),
                verified_subject_id: SUBJ.into(),
                max_ttl_s: Seconds(3_600),
                max_reservation_uusd: MicroUsd(350_000),
                expires_wall_s: 1_797_000_900,
                consumed: false,
                revoked: false,
            }),
            spec,
            verified_subject_id: Some(SUBJ.into()),
            ttl_s: Seconds(3_600),
            tail_s: Seconds(PHASE1_GCE_DEFAULT_TAIL_S),
            reconciliation_pending: false,
            open_gce_lease_count: 0,
            monthly_settled_uusd: MicroUsd(2_131_702),
            monthly_reserved_in_flight_uusd: MicroUsd::ZERO,
            trailing_hour_spend_uusd: MicroUsd::ZERO,
            owner_remaining_uusd: MicroUsd(3_000_000),
        }
    }

    #[test]
    fn phase1_standard_reservation_fits_inside_hourly_breaker() {
        let rate = checked_gce_hourly_rate_uusd(PHASE1_GCE_MACHINE_TYPE, 60).unwrap();
        assert_eq!(rate, MicroUsd(315_000));
        let reserved =
            checked_gce_reserved_uusd(rate, Seconds(3_600), Seconds(PHASE1_GCE_DEFAULT_TAIL_S))
                .unwrap();
        assert_eq!(reserved, MicroUsd(341_250));
        let decision = evaluate_gce_admission(&AdmissionPolicy::default(), &healthy_input());
        assert!(decision.allowed, "{:?}", decision.reasons);
    }

    #[test]
    fn spot_is_rejected_via_existing_gcp_policy() {
        let mut input = healthy_input();
        input.spec.provisioning_model = GceProvisioningModel::Spot;
        input.approval.as_mut().unwrap().spec.provisioning_model = GceProvisioningModel::Spot;
        let decision = evaluate_gce_admission(&AdmissionPolicy::default(), &input);
        assert!(!decision.allowed);
        assert!(
            decision
                .reasons
                .contains(&GceAdmissionBlockReason::GcpPolicy(
                    GcpBlockReason::GceSpotForbidden
                ))
        );
    }

    #[test]
    fn breaker_ceiling_owner_and_approval_mismatch_block_admission() {
        let mut input = healthy_input();
        input.trailing_hour_spend_uusd = MicroUsd(200_000);
        let d = evaluate_gce_admission(&AdmissionPolicy::default(), &input);
        assert!(!d.allowed);
        assert!(d.reasons.iter().any(|r| matches!(
            r,
            GceAdmissionBlockReason::GcpPolicy(GcpBlockReason::HourlyBreakerExceeded { .. })
        )));

        let mut input = healthy_input();
        input.approval.as_mut().unwrap().spec.bundle_generation = "999".into();
        let d = evaluate_gce_admission(&AdmissionPolicy::default(), &input);
        assert!(!d.allowed);
        assert!(d.reasons.contains(&GceAdmissionBlockReason::ApprovalMismatch {
            field: "build_spec".into()
        }));

        let mut input = healthy_input();
        input.owner_remaining_uusd = MicroUsd(100_000);
        let d = evaluate_gce_admission(&AdmissionPolicy::default(), &input);
        assert!(!d.allowed);
        assert!(d.reasons.iter().any(|r| matches!(
            r,
            GceAdmissionBlockReason::GcpPolicy(GcpBlockReason::OwnerBudgetExceeded { .. })
        )));

        let mut input = healthy_input();
        input.monthly_settled_uusd = MicroUsd(35_900_000);
        let d = evaluate_gce_admission(&AdmissionPolicy::default(), &input);
        assert!(!d.allowed);
        assert!(d.reasons.iter().any(|r| matches!(
            r,
            GceAdmissionBlockReason::GcpPolicy(GcpBlockReason::MonthlyCeilingExceeded { .. })
        )));
    }

    #[test]
    fn gce_fsm_unknown_is_recoverable_and_voided_obeys_anti_bypass() {
        assert!(!GceLeaseState::Unknown.is_terminal());
        assert!(GceLeaseState::Unknown.can_transition_to(GceLeaseState::Running));
        assert!(GceLeaseState::Unknown.can_transition_to(GceLeaseState::StopRequested));
        assert!(GceLeaseState::Unknown.can_transition_to(GceLeaseState::ReleaseConfirmed));
        assert!(can_gce_transition_to_voided(GceLeaseState::Reserved, false, false));
        assert!(!can_gce_transition_to_voided(GceLeaseState::Starting, true, false));
        assert!(can_gce_transition_to_voided(GceLeaseState::Starting, true, true));
        assert!(!can_gce_transition_with_latch(
            GceLeaseState::Unknown,
            GceLeaseState::Running,
            Some(100),
            true
        ));
    }

    #[test]
    fn min_ttl_and_exact_expiry_boundary_are_enforced_before_consumption() {
        let mut input = healthy_input();
        input.ttl_s = Seconds(29);
        let d = evaluate_gce_admission(&AdmissionPolicy::default(), &input);
        assert!(!d.allowed);
        assert!(d.reasons.iter().any(|r| matches!(
            r,
            GceAdmissionBlockReason::InvalidTtl { ttl_s: 29, .. }
        )));

        let mut ok_input = healthy_input();
        ok_input.ttl_s = Seconds(30);
        assert!(evaluate_gce_admission(&AdmissionPolicy::default(), &ok_input).allowed);

        let mut exp_input = healthy_input();
        exp_input.now_wall_s = exp_input.approval.as_ref().unwrap().expires_wall_s;
        let d_exp = evaluate_gce_admission(&AdmissionPolicy::default(), &exp_input);
        assert!(!d_exp.allowed);
        assert!(d_exp.reasons.iter().any(|r| matches!(
            r,
            GceAdmissionBlockReason::ApprovalExpired { .. }
        )));

        assert!(GceCreateOutcome::Dispatched.blocks_release_confirmation());
        assert!(GceCreateOutcome::OperationPending.blocks_release_confirmation());
        assert!(!GceCreateOutcome::Succeeded.blocks_release_confirmation());
        assert!(!GceCreateOutcome::Ambiguous.blocks_release_confirmation());
    }

    #[test]
    fn reservation_enforces_gce_60s_minimum_billable_duration() {
        let rate = checked_gce_hourly_rate_uusd(PHASE1_GCE_MACHINE_TYPE, 60).unwrap();
        assert_eq!(rate, MicroUsd(315_000));
        let reserved = checked_gce_reserved_uusd(rate, Seconds(30), Seconds(0)).unwrap();
        assert_eq!(reserved, MicroUsd(5_250));
    }
}
