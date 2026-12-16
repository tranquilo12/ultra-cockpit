use serde::{Deserialize, Serialize};

use crate::hardware::HardwareSpecKey;
use crate::lease::{Accelerator, LaneKind, LeaseState};
use crate::units::{MicroUsd, MilliCu, Seconds, UnitError, checked_reserved_mcu};

/// Policy parameters locked from Revision 2.1 + P0-1 mathematical correction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdmissionPolicy {
    pub max_gpu_lanes: u8,
    pub max_tpu_lanes: u8,
    pub max_combined_rate_mcu_h: MilliCu,
    pub hard_cliff_mcu: MilliCu,
    pub soft_floor_buffer_mcu: MilliCu,
    pub fifo_unlock_age_days: u16,
    pub settle_cooldown_s: Seconds,
    pub pre_gate_tail_s: Seconds,
    pub min_post_gate_tail_s: Seconds,
    /// Worst-case unverified overrun bound (seconds) proven by G1–G3 (default 2,160 s = 36 min).
    pub max_overrun_bound_s: Seconds,
    /// Maximum age of observed Colab balance before admission blocks (seconds).
    pub max_balance_age_s: Seconds,
    /// GCP monthly active spending ceiling (uUSD).
    pub gcp_active_ceiling_uusd: MicroUsd,
    /// GCP hard breaker reserve (uUSD).
    pub gcp_breaker_reserve_uusd: MicroUsd,
    /// GCP hourly spend breaker (uUSD/h).
    pub gcp_hourly_stop_uusd: MicroUsd,
}

impl Default for AdmissionPolicy {
    fn default() -> Self {
        Self {
            max_gpu_lanes: 1,
            max_tpu_lanes: 1,
            max_combined_rate_mcu_h: MilliCu::MAX_COMBINED_RATE_PER_H,
            hard_cliff_mcu: MilliCu::HARD_CLIFF,
            soft_floor_buffer_mcu: MilliCu(40_000), // 40.0 CU above 40.0 CU Hard Cliff = 80.0 CU Soft Floor
            fifo_unlock_age_days: 83,
            settle_cooldown_s: Seconds(1_200),
            pre_gate_tail_s: Seconds(5_400),
            min_post_gate_tail_s: Seconds(960),
            max_overrun_bound_s: Seconds(2_160), // 36-minute overrun bound
            max_balance_age_s: Seconds(900),
            gcp_active_ceiling_uusd: MicroUsd::ACTIVE_CEILING,
            gcp_breaker_reserve_uusd: MicroUsd::HARD_BREAKER_RESERVE,
            gcp_hourly_stop_uusd: MicroUsd::HOURLY_STOP_LIMIT,
        }
    }
}

/// Snapshot of an existing non-released lease used during admission evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveLeaseSummary {
    pub lease_id: String,
    pub lane: LaneKind,
    pub accelerator: Accelerator,
    pub state: LeaseState,
    pub rate_max_mcu_h: MilliCu,
    pub reserved_mcu: MilliCu,
    /// Wall-clock unix seconds when provider release was confirmed (None until RELEASE_CONFIRMED).
    pub release_confirmed_wall_s: Option<i64>,
}

/// Complete, explicitly defined inputs to the Colab admission proof (resolving P0-1).
///
/// Every variable in `B - E - L - W - T >= HARD_CLIFF + S` is typed and documented:
/// - `observed_balance_mcu` (`B`): Last verified Colab balance in mCU.
/// - `expiring_tranche_mcu` (`E`): FIFO tranche mCU expiring within the lease window (`ttl_s + tail_s + settle`).
/// - `active_leases` (`L`): Non-released leases holding lane slots and `reserved_mcu`.
/// - `unsettled_overrun_mcu` (`W`): Worst-case delayed billing / unconfirmed teardown overrun exposure in mCU
///   beyond `tail_s` already embedded in `T` and `L`.
/// - `proposed` (`T`): Proposed lease reservation `ceil(rate_max_mcu_h * (ttl_s + effective_tail_s) / 3600)`.
/// - `S`: Soft floor buffer (`40,000 mCU` while `oldest_fifo_tranche_age_days < 83`, else `0`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdmissionInput {
    pub now_wall_s: i64,
    pub observed_balance_mcu: MilliCu,
    pub balance_observed_wall_s: i64,
    pub expiring_tranche_mcu: MilliCu,
    pub oldest_fifo_tranche_age_days: u16,
    pub unsettled_delayed_charges_mcu: MilliCu,
    pub active_leases: Vec<ActiveLeaseSummary>,
    pub last_release_confirmed_wall_s: Option<i64>,
    pub reconciliation_pending: bool,
    pub gates_g1_g3_passed: bool,
    pub all_12_gates_current: bool,
    pub proposed_accelerator: Accelerator,
    pub proposed_ttl_s: Seconds,
    /// Optional explicit tail override; clamped to at least `pre_gate_tail_s` (before G1-G3)
    /// or `min_post_gate_tail_s` (after G1-G3).
    pub requested_tail_s: Option<Seconds>,
    /// Owner monthly quota remaining in mCU.
    pub owner_remaining_mcu: MilliCu,
    /// Whether this request is a failover replacement for an existing GPU lease.
    pub replacing_lease_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AdmissionBlockReason {
    ArithmeticError(String),
    ReconciliationPending,
    UnresolvedLeaseState {
        lease_id: String,
        state: LeaseState,
    },
    StaleBalanceObservation {
        age_s: i64,
        max_age_s: u64,
    },
    GatesNotCurrent,
    SettlementCooldownActive {
        seconds_remaining: i64,
    },
    BalanceNotRefreshedAfterRelease {
        release_wall_s: i64,
        balance_wall_s: i64,
    },
    LaneOccupied {
        lane: LaneKind,
        existing_lease_id: String,
    },
    CombinedRateExceeded {
        combined_mcu_h: MilliCu,
        cap_mcu_h: MilliCu,
    },
    OwnerQuotaExceeded {
        needed_mcu: MilliCu,
        remaining_mcu: MilliCu,
    },
    ReserveFloorBreached {
        post_admission_mcu: MilliCu,
        required_floor_mcu: MilliCu,
        worst_case_overrun_buffer_mcu: MilliCu,
    },
    HardCliffOverrunExposure {
        worst_case_balance_after_overrun_mcu: MilliCu,
        hard_cliff_mcu: MilliCu,
    },
    ZeroTtlRejected,
    /// `replacing_lease_id` is set. A replacement must stop and settle the old lease first.
    FailoverReplacementUnsupported,
    /// The request has no verified Google subject.
    SubjectUnverified,
    /// This workload profile cannot use this evaluation path.
    ProfileNotAdmissible {
        workload: WorkloadProfile,
    },
    LatestCheckFailed,
    CheckReliabilityLow,
    /// The runtime list is missing, for example after a timeout. Missing is not zero.
    RuntimeInventoryUnknown,
    RuntimesPresent {
        listed: u32,
        assignments: u32,
    },
    LiveRateNotZero {
        live_rate_mcu_h: MilliCu,
    },
    UnsupportedHardware {
        hardware_key: String,
    },
    UnknownReservationRate {
        rate_mcu_h: MilliCu,
    },
    /// Calibration hardware has no measured rate, so it must reserve the full cap.
    CalibrationRateNotAtCap {
        rate_mcu_h: MilliCu,
        cap_mcu_h: MilliCu,
    },
    CalibrationApprovalMissing,
    CalibrationApprovalExpired {
        expires_wall_s: i64,
    },
    CalibrationApprovalMismatch {
        field: String,
    },
    CalibrationTtlExceeded {
        ttl_s: Seconds,
        max_ttl_s: Seconds,
    },
    CalibrationReservationExceeded {
        needed_mcu: MilliCu,
        max_mcu: MilliCu,
    },
    SubjectEarlyCeilingExceeded {
        needed_mcu: MilliCu,
        remaining_mcu: MilliCu,
    },
    ImageVersionUnknown,
    AttachGateNotPassed {
        image_version: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdmissionDecision {
    pub allowed: bool,
    pub effective_tail_s: Seconds,
    pub proposed_reserved_mcu: MilliCu,
    pub combined_rate_mcu_h: MilliCu,
    /// Worst-case overrun margin required so that even a `max_overrun_bound_s` runaway at
    /// `combined_rate_mcu_h` leaves balance >= `HARD_CLIFF` (P0-1 proof!).
    pub overrun_exposure_mcu: MilliCu,
    pub required_floor_mcu: MilliCu,
    pub projected_post_admission_mcu: MilliCu,
    pub projected_worst_case_after_overrun_mcu: MilliCu,
    pub reasons: Vec<AdmissionBlockReason>,
}

/// Evaluate Colab admission deterministically with full P0-1 overrun proof.
pub fn evaluate_admission(
    policy: &AdmissionPolicy,
    input: &AdmissionInput,
) -> AdmissionDecision {
    let mut reasons = opening_reasons(input.proposed_ttl_s, input.reconciliation_pending);

    if !input.all_12_gates_current {
        reasons.push(AdmissionBlockReason::GatesNotCurrent);
    }

    if input.replacing_lease_id.is_some() {
        reasons.push(AdmissionBlockReason::FailoverReplacementUnsupported);
    }

    let request = CoreRequest {
        now_wall_s: input.now_wall_s,
        observed_balance_mcu: input.observed_balance_mcu,
        balance_observed_wall_s: input.balance_observed_wall_s,
        max_balance_age_s: policy.max_balance_age_s,
        expiring_tranche_mcu: input.expiring_tranche_mcu,
        oldest_fifo_tranche_age_days: input.oldest_fifo_tranche_age_days,
        unsettled_delayed_charges_mcu: input.unsettled_delayed_charges_mcu,
        last_release_confirmed_wall_s: input.last_release_confirmed_wall_s,
        leases: input
            .active_leases
            .iter()
            .map(|l| CoreLease {
                lease_id: &l.lease_id,
                lane: l.lane,
                state: l.state,
                rate_max_mcu_h: l.rate_max_mcu_h,
                reserved_mcu: l.reserved_mcu,
                release_confirmed_wall_s: l.release_confirmed_wall_s,
                shares_cap: true,
                shares_balance: true,
            })
            .collect(),
        proposed_lane: Some(input.proposed_accelerator.lane()),
        proposed_rate_mcu_h: input.proposed_accelerator.surged_rate_mcu_h(),
        external_rate_mcu_h: MilliCu::ZERO,
        ttl_s: input.proposed_ttl_s,
        effective_tail_s: effective_tail(
            minimum_tail(policy, input.gates_g1_g3_passed),
            input.requested_tail_s,
        ),
        owner_remaining_mcu: input.owner_remaining_mcu,
    };
    let core = run_core(policy, &request, &mut reasons);

    AdmissionDecision {
        allowed: reasons.is_empty(),
        effective_tail_s: request.effective_tail_s,
        proposed_reserved_mcu: core.proposed_reserved_mcu,
        combined_rate_mcu_h: core.combined_rate_mcu_h,
        overrun_exposure_mcu: core.overrun_exposure_mcu,
        required_floor_mcu: core.required_floor_mcu,
        projected_post_admission_mcu: core.projected_post_admission_mcu,
        projected_worst_case_after_overrun_mcu: core.projected_worst_case_after_overrun_mcu,
        reasons,
    }
}

/// One existing lease, as the shared admission core sees it.
struct CoreLease<'a> {
    lease_id: &'a str,
    lane: LaneKind,
    state: LeaseState,
    rate_max_mcu_h: MilliCu,
    reserved_mcu: MilliCu,
    release_confirmed_wall_s: Option<i64>,
    /// Counts toward the lane and rate caps.
    shares_cap: bool,
    /// Draws on the observed balance.
    shares_balance: bool,
}

struct CoreRequest<'a> {
    now_wall_s: i64,
    observed_balance_mcu: MilliCu,
    balance_observed_wall_s: i64,
    max_balance_age_s: Seconds,
    expiring_tranche_mcu: MilliCu,
    oldest_fifo_tranche_age_days: u16,
    unsettled_delayed_charges_mcu: MilliCu,
    last_release_confirmed_wall_s: Option<i64>,
    leases: Vec<CoreLease<'a>>,
    proposed_lane: Option<LaneKind>,
    proposed_rate_mcu_h: MilliCu,
    /// Observed consumption that no ledger lease explains.
    external_rate_mcu_h: MilliCu,
    ttl_s: Seconds,
    effective_tail_s: Seconds,
    owner_remaining_mcu: MilliCu,
}

struct CoreOutcome {
    proposed_reserved_mcu: MilliCu,
    combined_rate_mcu_h: MilliCu,
    overrun_exposure_mcu: MilliCu,
    required_floor_mcu: MilliCu,
    projected_post_admission_mcu: MilliCu,
    projected_worst_case_after_overrun_mcu: MilliCu,
}

fn opening_reasons(ttl_s: Seconds, reconciliation_pending: bool) -> Vec<AdmissionBlockReason> {
    let mut reasons = Vec::new();
    if ttl_s.0 == 0 {
        reasons.push(AdmissionBlockReason::ZeroTtlRejected);
    }
    if reconciliation_pending {
        reasons.push(AdmissionBlockReason::ReconciliationPending);
    }
    reasons
}

/// Effective minimum tail: 5,400 s before G1-G3 pass, 960 s after.
fn minimum_tail(policy: &AdmissionPolicy, gates_g1_g3_passed: bool) -> Seconds {
    if gates_g1_g3_passed {
        policy.min_post_gate_tail_s
    } else {
        policy.pre_gate_tail_s
    }
}

fn effective_tail(minimum: Seconds, requested: Option<Seconds>) -> Seconds {
    requested.map_or(minimum, |t| Seconds(t.0.max(minimum.0)))
}

/// Checks and balance proof that every admission path shares.
fn run_core(
    policy: &AdmissionPolicy,
    request: &CoreRequest<'_>,
    reasons: &mut Vec<AdmissionBlockReason>,
) -> CoreOutcome {
    let balance_age = request
        .now_wall_s
        .saturating_sub(request.balance_observed_wall_s);
    if balance_age < 0 || (balance_age as u64) > request.max_balance_age_s.0 {
        reasons.push(AdmissionBlockReason::StaleBalanceObservation {
            age_s: balance_age,
            max_age_s: request.max_balance_age_s.0,
        });
    }

    // Check settlement cooldown and post-release balance refresh.
    let mut latest_release = request.last_release_confirmed_wall_s;
    for lease in &request.leases {
        if (lease.shares_cap || lease.shares_balance) && lease.state.blocks_new_admission() {
            reasons.push(AdmissionBlockReason::UnresolvedLeaseState {
                lease_id: lease.lease_id.to_string(),
                state: lease.state,
            });
        }
        if lease.shares_balance {
            latest_release = latest_release.max(lease.release_confirmed_wall_s);
        }
    }

    if let Some(rel_wall) = latest_release {
        let ready_at = rel_wall.saturating_add(policy.settle_cooldown_s.0 as i64);
        if request.now_wall_s < ready_at {
            reasons.push(AdmissionBlockReason::SettlementCooldownActive {
                seconds_remaining: ready_at - request.now_wall_s,
            });
        }
        if request.balance_observed_wall_s < ready_at {
            reasons.push(AdmissionBlockReason::BalanceNotRefreshedAfterRelease {
                release_wall_s: rel_wall,
                balance_wall_s: request.balance_observed_wall_s,
            });
        }
    }

    // Every non-terminal lease holds its lane, its rate and its reservation. This is the same
    // set that the SQLite combined-rate triggers count.
    let mut combined_rate = request.proposed_rate_mcu_h;
    match combined_rate.checked_add(request.external_rate_mcu_h) {
        Ok(v) => combined_rate = v,
        Err(e) => reasons.push(AdmissionBlockReason::ArithmeticError(e.to_string())),
    }
    let mut active_reserved_sum = MilliCu::ZERO;

    for lease in request.leases.iter().filter(|l| !l.state.is_terminal()) {
        if lease.rate_max_mcu_h.0 < 0 || lease.reserved_mcu.0 < 0 {
            reasons.push(AdmissionBlockReason::ArithmeticError(format!(
                "negative rate or reservation on lease {}",
                lease.lease_id
            )));
        }
        if lease.shares_cap {
            if Some(lease.lane) == request.proposed_lane {
                reasons.push(AdmissionBlockReason::LaneOccupied {
                    lane: lease.lane,
                    existing_lease_id: lease.lease_id.to_string(),
                });
            }
            match combined_rate.checked_add(lease.rate_max_mcu_h) {
                Ok(v) => combined_rate = v,
                Err(e) => reasons.push(AdmissionBlockReason::ArithmeticError(e.to_string())),
            }
        }
        if lease.shares_balance {
            match active_reserved_sum.checked_add(lease.reserved_mcu) {
                Ok(v) => active_reserved_sum = v,
                Err(e) => reasons.push(AdmissionBlockReason::ArithmeticError(e.to_string())),
            }
        }
    }

    if combined_rate > policy.max_combined_rate_mcu_h {
        reasons.push(AdmissionBlockReason::CombinedRateExceeded {
            combined_mcu_h: combined_rate,
            cap_mcu_h: policy.max_combined_rate_mcu_h,
        });
    }

    let proposed_rate = request.proposed_rate_mcu_h;
    let proposed_reserved_mcu =
        match checked_reserved_mcu(proposed_rate, request.ttl_s, request.effective_tail_s) {
            Ok(v) => v,
            Err(e) => {
                reasons.push(AdmissionBlockReason::ArithmeticError(e.to_string()));
                MilliCu::ZERO
            }
        };

    if proposed_reserved_mcu > request.owner_remaining_mcu {
        reasons.push(AdmissionBlockReason::OwnerQuotaExceeded {
            needed_mcu: proposed_reserved_mcu,
            remaining_mcu: request.owner_remaining_mcu,
        });
    }

    // P0-1 Overrun Proof:
    // Calculate worst-case overrun at `combined_rate` over `policy.max_overrun_bound_s`.
    // Whatever portion of that overrun is NOT already covered by `effective_tail_s` at `proposed_rate`
    // is explicit residual overrun exposure `W_overrun` added to `W` (unsettled delayed charges).
    let worst_case_overrun_total =
        match checked_reserved_mcu(combined_rate, policy.max_overrun_bound_s, Seconds(0)) {
            Ok(v) => v,
            Err(e) => {
                reasons.push(AdmissionBlockReason::ArithmeticError(e.to_string()));
                MilliCu::ZERO
            }
        };
    let tail_already_reserved =
        match checked_reserved_mcu(proposed_rate, Seconds(0), request.effective_tail_s) {
            Ok(v) => v,
            Err(e) => {
                reasons.push(AdmissionBlockReason::ArithmeticError(e.to_string()));
                MilliCu::ZERO
            }
        };
    let residual_overrun_mcu = MilliCu(
        worst_case_overrun_total
            .0
            .saturating_sub(tail_already_reserved.0)
            .max(0),
    );
    let total_w_mcu = match request
        .unsettled_delayed_charges_mcu
        .checked_add(residual_overrun_mcu)
    {
        Ok(v) => v,
        Err(e) => {
            reasons.push(AdmissionBlockReason::ArithmeticError(e.to_string()));
            MilliCu(i64::MAX / 2)
        }
    };

    // Soft floor buffer S: 40.0 CU until oldest FIFO tranche reaches day 83, then 0.
    let soft_buffer = if request.oldest_fifo_tranche_age_days >= policy.fifo_unlock_age_days {
        MilliCu::ZERO
    } else {
        policy.soft_floor_buffer_mcu
    };
    let required_floor_mcu = policy
        .hard_cliff_mcu
        .checked_add(soft_buffer)
        .unwrap_or(MilliCu(i64::MAX));

    // Exact equation: B - E - L - W - T >= HARD_CLIFF + S
    let post_admission = (|| -> Result<MilliCu, UnitError> {
        let b_minus_e = request
            .observed_balance_mcu
            .checked_sub(request.expiring_tranche_mcu)?;
        let minus_l = b_minus_e.checked_sub(active_reserved_sum)?;
        let minus_w = minus_l.checked_sub(total_w_mcu)?;
        minus_w.checked_sub(proposed_reserved_mcu)
    })();

    let projected_post_admission_mcu = match post_admission {
        Ok(v) => v,
        Err(e) => {
            reasons.push(AdmissionBlockReason::ArithmeticError(e.to_string()));
            MilliCu(i64::MIN)
        }
    };

    if projected_post_admission_mcu < required_floor_mcu {
        reasons.push(AdmissionBlockReason::ReserveFloorBreached {
            post_admission_mcu: projected_post_admission_mcu,
            required_floor_mcu,
            worst_case_overrun_buffer_mcu: total_w_mcu,
        });
    }

    // Explicit second check: even if nominal `ttl_s` expires and a full `max_overrun_bound_s`
    // runaway occurs at `combined_rate` on top of unsettled delayed charges, balance must remain
    // strictly >= HARD_CLIFF (40.0 CU)!
    let nominal_burn_mcu =
        checked_reserved_mcu(proposed_rate, request.ttl_s, Seconds(0)).unwrap_or(MilliCu::ZERO);
    let projected_worst_case_after_overrun_mcu = request
        .observed_balance_mcu
        .0
        .saturating_sub(request.expiring_tranche_mcu.0)
        .saturating_sub(active_reserved_sum.0)
        .saturating_sub(request.unsettled_delayed_charges_mcu.0)
        .saturating_sub(nominal_burn_mcu.0)
        .saturating_sub(worst_case_overrun_total.0);
    let projected_worst_case_after_overrun_mcu = MilliCu(projected_worst_case_after_overrun_mcu);

    if projected_worst_case_after_overrun_mcu < policy.hard_cliff_mcu {
        reasons.push(AdmissionBlockReason::HardCliffOverrunExposure {
            worst_case_balance_after_overrun_mcu: projected_worst_case_after_overrun_mcu,
            hard_cliff_mcu: policy.hard_cliff_mcu,
        });
    }

    CoreOutcome {
        proposed_reserved_mcu,
        combined_rate_mcu_h: combined_rate,
        overrun_exposure_mcu: total_w_mcu,
        required_floor_mcu,
        projected_post_admission_mcu,
        projected_worst_case_after_overrun_mcu,
    }
}

/// Maximum age of the account reading for a calibration.
pub const CALIBRATION_MAX_BALANCE_AGE_S: Seconds = Seconds(60);

/// Workload class of a request (decision D1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WorkloadProfile {
    AccountMonitor,
    InteractiveCompute,
    SupervisedExecution,
    UnattendedExecution,
    ExternalStorage,
    AgentExecution,
    Calibration,
}

impl WorkloadProfile {
    /// Gates that must always be current before a create request of this profile.
    ///
    /// The caller adds the conditional gates: G2 and G9 when the workload uses them, and G6 for
    /// a long storage job. The result of the whole set is `workload_gates_current`.
    pub const fn pre_create_gates(self) -> &'static [&'static str] {
        match self {
            Self::AccountMonitor | Self::Calibration => &[],
            Self::InteractiveCompute | Self::SupervisedExecution => &["G1", "G11"],
            Self::UnattendedExecution => &["G1", "G3", "G11"],
            Self::ExternalStorage => &["G1", "G5", "G11"],
            Self::AgentExecution => &["G1", "G8", "G11"],
        }
    }

    /// True if G4 must pass for the runtime image after create and before attach.
    pub const fn requires_attach_g4(self) -> bool {
        !matches!(self, Self::AccountMonitor | Self::Calibration)
    }
}

/// Which leases share the lane and rate caps (decision D6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CapScope {
    /// Option 6A: one cap over all accounts together.
    #[default]
    Global,
    /// Option 6B: one cap for each verified Google subject.
    PerVerifiedSubject,
}

/// Snapshot of an existing lease for the v2 evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeLeaseSummary {
    pub lease_id: String,
    /// `None` for a lease without a known account. It then counts against every subject.
    pub verified_subject_id: Option<String>,
    pub lane: LaneKind,
    pub hardware_key: HardwareSpecKey,
    pub state: LeaseState,
    pub rate_max_mcu_h: MilliCu,
    pub reserved_mcu: MilliCu,
    pub release_confirmed_wall_s: Option<i64>,
}

/// One-time approval for one calibration. The ledger passes only an unconsumed approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationApprovalSpec {
    pub approval_id: String,
    pub verified_subject_id: String,
    pub owner_id: String,
    pub hardware_key: HardwareSpecKey,
    pub diagnostic_sha256: String,
    pub max_ttl_s: Seconds,
    pub max_reservation_mcu: MilliCu,
    pub expires_wall_s: i64,
}

/// Inputs of the v2 admission and calibration evaluations.
///
/// The account fields describe the requesting account only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeAdmissionInput {
    pub now_wall_s: i64,
    pub observed_balance_mcu: MilliCu,
    pub balance_observed_wall_s: i64,
    pub expiring_tranche_mcu: MilliCu,
    pub oldest_fifo_tranche_age_days: u16,
    pub unsettled_delayed_charges_mcu: MilliCu,
    /// Leases of all accounts. The evaluation selects by `cap_scope` and subject.
    pub active_leases: Vec<RuntimeLeaseSummary>,
    pub last_release_confirmed_wall_s: Option<i64>,
    pub reconciliation_pending: bool,
    pub cap_scope: CapScope,
    pub verified_subject_id: Option<String>,
    pub owner_id: String,
    pub hardware_key: HardwareSpecKey,
    pub workload: WorkloadProfile,
    /// Rate to reserve: the calibrated rate, or the full cap for a calibration.
    pub reservation_rate_mcu_h: MilliCu,
    pub proposed_ttl_s: Seconds,
    pub requested_tail_s: Option<Seconds>,
    pub latest_check_succeeded: bool,
    /// `None` when the runtime list was not read.
    pub runtimes_listed_count: Option<u32>,
    pub active_assignments: u32,
    pub live_rate_mcu_h: MilliCu,
    pub check_reliability_ok: bool,
    /// Project budget that remains, pooled over all accounts, less open reservations.
    pub owner_remaining_mcu: MilliCu,
    /// What remains of the 920 CU early ceiling of this subject, less open reservations.
    pub subject_early_remaining_mcu: MilliCu,
    pub gates_g1_g3_passed: bool,
    pub workload_gates_current: bool,
    pub calibration_approval: Option<CalibrationApprovalSpec>,
    /// Hash of the diagnostic program that would run. Calibration only.
    pub diagnostic_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeAdmissionDecision {
    pub allowed: bool,
    pub effective_tail_s: Seconds,
    pub proposed_reserved_mcu: MilliCu,
    /// Proposed rate, plus the leases in the cap scope, plus the observed rate above the
    /// planned rates of the active leases of this subject.
    pub combined_rate_mcu_h: MilliCu,
    pub remaining_rate_capacity_mcu_h: MilliCu,
    pub overrun_exposure_mcu: MilliCu,
    pub required_floor_mcu: MilliCu,
    pub projected_post_admission_mcu: MilliCu,
    pub projected_worst_case_after_overrun_mcu: MilliCu,
    pub reasons: Vec<AdmissionBlockReason>,
}

/// Production admission. The gate set of the workload profile must be current.
pub fn evaluate_runtime_admission(
    policy: &AdmissionPolicy,
    input: &RuntimeAdmissionInput,
) -> RuntimeAdmissionDecision {
    let mut reasons = opening_reasons(input.proposed_ttl_s, input.reconciliation_pending);
    if matches!(
        input.workload,
        WorkloadProfile::AccountMonitor | WorkloadProfile::Calibration
    ) {
        reasons.push(AdmissionBlockReason::ProfileNotAdmissible {
            workload: input.workload,
        });
    }
    if !input.workload_gates_current {
        reasons.push(AdmissionBlockReason::GatesNotCurrent);
    }
    let tail = effective_tail(
        minimum_tail(policy, input.gates_g1_g3_passed),
        input.requested_tail_s,
    );
    evaluate_v2(policy, input, tail, policy.max_balance_age_s, reasons)
}

/// Calibration admission. A one-time approval and an idle account replace the gate check.
///
/// All other protections stay. The tail is never shorter than the pre-gate tail.
pub fn evaluate_calibration(
    policy: &AdmissionPolicy,
    input: &RuntimeAdmissionInput,
) -> RuntimeAdmissionDecision {
    let mut reasons = opening_reasons(input.proposed_ttl_s, input.reconciliation_pending);
    if input.workload != WorkloadProfile::Calibration {
        reasons.push(AdmissionBlockReason::ProfileNotAdmissible {
            workload: input.workload,
        });
    }
    let listed = input.runtimes_listed_count.unwrap_or(0);
    if listed > 0 || input.active_assignments > 0 {
        reasons.push(AdmissionBlockReason::RuntimesPresent {
            listed,
            assignments: input.active_assignments,
        });
    }
    if input.live_rate_mcu_h.0 != 0 {
        reasons.push(AdmissionBlockReason::LiveRateNotZero {
            live_rate_mcu_h: input.live_rate_mcu_h,
        });
    }
    if input.reservation_rate_mcu_h != policy.max_combined_rate_mcu_h {
        reasons.push(AdmissionBlockReason::CalibrationRateNotAtCap {
            rate_mcu_h: input.reservation_rate_mcu_h,
            cap_mcu_h: policy.max_combined_rate_mcu_h,
        });
    }
    let tail = effective_tail(policy.pre_gate_tail_s, input.requested_tail_s);
    let mut decision = evaluate_v2(policy, input, tail, CALIBRATION_MAX_BALANCE_AGE_S, reasons);
    check_calibration_approval(input, decision.proposed_reserved_mcu, &mut decision.reasons);
    decision.allowed = decision.reasons.is_empty();
    decision
}

/// G4 check after create and before attach, for the image that the runtime reports.
pub fn evaluate_attach_g4(
    g4_passed_for_image: bool,
    image_version: Option<&str>,
) -> Result<(), AdmissionBlockReason> {
    let Some(image) = image_version.filter(|v| !v.is_empty()) else {
        return Err(AdmissionBlockReason::ImageVersionUnknown);
    };
    if !g4_passed_for_image {
        return Err(AdmissionBlockReason::AttachGateNotPassed {
            image_version: image.to_string(),
        });
    }
    Ok(())
}

fn non_empty(subject: &Option<String>) -> Option<&str> {
    subject.as_deref().filter(|s| !s.is_empty())
}

fn evaluate_v2(
    policy: &AdmissionPolicy,
    input: &RuntimeAdmissionInput,
    effective_tail_s: Seconds,
    max_balance_age_s: Seconds,
    mut reasons: Vec<AdmissionBlockReason>,
) -> RuntimeAdmissionDecision {
    let subject = non_empty(&input.verified_subject_id);
    if subject.is_none() {
        reasons.push(AdmissionBlockReason::SubjectUnverified);
    }
    if !input.latest_check_succeeded {
        reasons.push(AdmissionBlockReason::LatestCheckFailed);
    }
    if !input.check_reliability_ok {
        reasons.push(AdmissionBlockReason::CheckReliabilityLow);
    }
    if input.runtimes_listed_count.is_none() {
        reasons.push(AdmissionBlockReason::RuntimeInventoryUnknown);
    }
    if input.live_rate_mcu_h.0 < 0 {
        reasons.push(AdmissionBlockReason::ArithmeticError(
            "negative live rate".to_string(),
        ));
    }
    let proposed_lane = input.hardware_key.infer_lane();
    if proposed_lane.is_none() {
        reasons.push(AdmissionBlockReason::UnsupportedHardware {
            hardware_key: input.hardware_key.canonical_key(),
        });
    }
    if input.reservation_rate_mcu_h.0 <= 0 {
        reasons.push(AdmissionBlockReason::UnknownReservationRate {
            rate_mcu_h: input.reservation_rate_mcu_h,
        });
    }

    let mut explained_rate = 0_i64;
    let leases = input
        .active_leases
        .iter()
        .map(|l| {
            let owner = non_empty(&l.verified_subject_id);
            // An unknown subject on either side counts as the same subject.
            let same_account = owner.is_none() || subject.is_none() || owner == subject;
            // Only a confirmed runtime explains consumption. A reserved or starting lease
            // must not hide the use of a runtime that Cockpit does not own.
            if owner.is_some() && owner == subject && l.state == LeaseState::Active {
                explained_rate = explained_rate.saturating_add(l.rate_max_mcu_h.0.max(0));
            }
            CoreLease {
                lease_id: &l.lease_id,
                lane: l.lane,
                state: l.state,
                rate_max_mcu_h: l.rate_max_mcu_h,
                reserved_mcu: l.reserved_mcu,
                release_confirmed_wall_s: l.release_confirmed_wall_s,
                shares_cap: input.cap_scope == CapScope::Global || same_account,
                shares_balance: same_account,
            }
        })
        .collect();
    let external_rate = input
        .live_rate_mcu_h
        .0
        .saturating_sub(explained_rate)
        .max(0);

    let request = CoreRequest {
        now_wall_s: input.now_wall_s,
        observed_balance_mcu: input.observed_balance_mcu,
        balance_observed_wall_s: input.balance_observed_wall_s,
        max_balance_age_s,
        expiring_tranche_mcu: input.expiring_tranche_mcu,
        oldest_fifo_tranche_age_days: input.oldest_fifo_tranche_age_days,
        unsettled_delayed_charges_mcu: input.unsettled_delayed_charges_mcu,
        last_release_confirmed_wall_s: input.last_release_confirmed_wall_s,
        leases,
        proposed_lane,
        proposed_rate_mcu_h: MilliCu(input.reservation_rate_mcu_h.0.max(0)),
        external_rate_mcu_h: MilliCu(external_rate),
        ttl_s: input.proposed_ttl_s,
        effective_tail_s,
        owner_remaining_mcu: input.owner_remaining_mcu,
    };
    let core = run_core(policy, &request, &mut reasons);

    if core.proposed_reserved_mcu > input.subject_early_remaining_mcu {
        reasons.push(AdmissionBlockReason::SubjectEarlyCeilingExceeded {
            needed_mcu: core.proposed_reserved_mcu,
            remaining_mcu: input.subject_early_remaining_mcu,
        });
    }

    let remaining_rate = policy
        .max_combined_rate_mcu_h
        .0
        .saturating_sub(core.combined_rate_mcu_h.0)
        .max(0);
    RuntimeAdmissionDecision {
        allowed: reasons.is_empty(),
        effective_tail_s,
        proposed_reserved_mcu: core.proposed_reserved_mcu,
        combined_rate_mcu_h: core.combined_rate_mcu_h,
        remaining_rate_capacity_mcu_h: MilliCu(remaining_rate),
        overrun_exposure_mcu: core.overrun_exposure_mcu,
        required_floor_mcu: core.required_floor_mcu,
        projected_post_admission_mcu: core.projected_post_admission_mcu,
        projected_worst_case_after_overrun_mcu: core.projected_worst_case_after_overrun_mcu,
        reasons,
    }
}

fn check_calibration_approval(
    input: &RuntimeAdmissionInput,
    reserved_mcu: MilliCu,
    reasons: &mut Vec<AdmissionBlockReason>,
) {
    let Some(approval) = &input.calibration_approval else {
        reasons.push(AdmissionBlockReason::CalibrationApprovalMissing);
        return;
    };
    if input.now_wall_s >= approval.expires_wall_s {
        reasons.push(AdmissionBlockReason::CalibrationApprovalExpired {
            expires_wall_s: approval.expires_wall_s,
        });
    }
    let bindings = [
        ("approval_id", !approval.approval_id.is_empty()),
        (
            "verified_subject_id",
            non_empty(&input.verified_subject_id) == Some(approval.verified_subject_id.as_str()),
        ),
        (
            "owner_id",
            !approval.owner_id.is_empty() && approval.owner_id == input.owner_id,
        ),
        ("hardware_key", approval.hardware_key == input.hardware_key),
        (
            "diagnostic_sha256",
            non_empty(&input.diagnostic_sha256) == Some(approval.diagnostic_sha256.as_str()),
        ),
    ];
    for (field, matches) in bindings {
        if !matches {
            reasons.push(AdmissionBlockReason::CalibrationApprovalMismatch {
                field: field.to_string(),
            });
        }
    }
    if input.proposed_ttl_s > approval.max_ttl_s {
        reasons.push(AdmissionBlockReason::CalibrationTtlExceeded {
            ttl_s: input.proposed_ttl_s,
            max_ttl_s: approval.max_ttl_s,
        });
    }
    if reserved_mcu > approval.max_reservation_mcu {
        reasons.push(AdmissionBlockReason::CalibrationReservationExceeded {
            needed_mcu: reserved_mcu,
            max_mcu: approval.max_reservation_mcu,
        });
    }
}

/// GCP Developer Program credit admission check (integer microdollars, P0-8 / Section 2.8).
/// Never assumes the 95% cache discount when computing maximum authorized exposure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcpAdmissionInput {
    pub monthly_settled_uusd: MicroUsd,
    pub monthly_reserved_in_flight_uusd: MicroUsd,
    pub trailing_hour_spend_uusd: MicroUsd,
    pub proposed_max_cost_uusd: MicroUsd,
    pub owner_remaining_uusd: MicroUsd,
    pub cloud_run_gpu_enabled: bool,
    pub gce_spot_cost_uusd: MicroUsd,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GcpBlockReason {
    CloudRunGpuForbidden,
    GceSpotForbidden,
    NegativeOrZeroCost,
    HourlyBreakerExceeded {
        projected_uusd: MicroUsd,
        limit_uusd: MicroUsd,
    },
    MonthlyCeilingExceeded {
        projected_uusd: MicroUsd,
        ceiling_uusd: MicroUsd,
    },
    OwnerBudgetExceeded {
        proposed_uusd: MicroUsd,
        remaining_uusd: MicroUsd,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcpDecision {
    pub allowed: bool,
    pub projected_monthly_uusd: MicroUsd,
    pub projected_hourly_uusd: MicroUsd,
    pub reasons: Vec<GcpBlockReason>,
}

pub fn evaluate_gcp_admission(
    policy: &AdmissionPolicy,
    input: &GcpAdmissionInput,
) -> GcpDecision {
    let mut reasons = Vec::new();
    if input.cloud_run_gpu_enabled {
        reasons.push(GcpBlockReason::CloudRunGpuForbidden);
    }
    if input.gce_spot_cost_uusd.0 > 0 {
        reasons.push(GcpBlockReason::GceSpotForbidden);
    }
    if input.proposed_max_cost_uusd.0 <= 0 {
        reasons.push(GcpBlockReason::NegativeOrZeroCost);
    }
    let projected_monthly = MicroUsd(
        input
            .monthly_settled_uusd
            .0
            .saturating_add(input.monthly_reserved_in_flight_uusd.0)
            .saturating_add(input.proposed_max_cost_uusd.0),
    );
    let projected_hourly = MicroUsd(
        input
            .trailing_hour_spend_uusd
            .0
            .saturating_add(input.proposed_max_cost_uusd.0),
    );
    if projected_hourly > policy.gcp_hourly_stop_uusd {
        reasons.push(GcpBlockReason::HourlyBreakerExceeded {
            projected_uusd: projected_hourly,
            limit_uusd: policy.gcp_hourly_stop_uusd,
        });
    }
    if projected_monthly > policy.gcp_active_ceiling_uusd {
        reasons.push(GcpBlockReason::MonthlyCeilingExceeded {
            projected_uusd: projected_monthly,
            ceiling_uusd: policy.gcp_active_ceiling_uusd,
        });
    }
    if input.proposed_max_cost_uusd > input.owner_remaining_uusd {
        reasons.push(GcpBlockReason::OwnerBudgetExceeded {
            proposed_uusd: input.proposed_max_cost_uusd,
            remaining_uusd: input.owner_remaining_uusd,
        });
    }
    GcpDecision {
        allowed: reasons.is_empty(),
        projected_monthly_uusd: projected_monthly,
        projected_hourly_uusd: projected_hourly,
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy_input() -> AdmissionInput {
        AdmissionInput {
            now_wall_s: 1_796_000_000,
            observed_balance_mcu: MilliCu(750_000),
            balance_observed_wall_s: 1_795_999_990,
            expiring_tranche_mcu: MilliCu::ZERO,
            oldest_fifo_tranche_age_days: 30,
            unsettled_delayed_charges_mcu: MilliCu::ZERO,
            active_leases: vec![],
            last_release_confirmed_wall_s: None,
            reconciliation_pending: false,
            gates_g1_g3_passed: true,
            all_12_gates_current: true,
            proposed_accelerator: Accelerator::G4Blackwell,
            proposed_ttl_s: Seconds(2_100), // 35 min
            requested_tail_s: None,
            owner_remaining_mcu: MilliCu(460_000),
            replacing_lease_id: None,
        }
    }

    #[test]
    fn allows_g4_plus_tpu_v5e1_under_18000_cap() {
        let policy = AdmissionPolicy::default();
        let mut inp = healthy_input();
        inp.active_leases.push(ActiveLeaseSummary {
            lease_id: "l-gpu-1".into(),
            lane: LaneKind::Gpu,
            accelerator: Accelerator::G4Blackwell,
            state: LeaseState::Active,
            rate_max_mcu_h: Accelerator::G4Blackwell.surged_rate_mcu_h(),
            reserved_mcu: MilliCu(10_948),
            release_confirmed_wall_s: None,
        });
        inp.proposed_accelerator = Accelerator::TpuV5e1;
        let dec = evaluate_admission(&policy, &inp);
        assert!(dec.allowed, "expected allow, got {:?}", dec.reasons);
        assert_eq!(dec.combined_rate_mcu_h, MilliCu(16_434));
    }

    #[test]
    fn blocks_g4_plus_tpu_v6e1_19884_exceeds_18000() {
        let policy = AdmissionPolicy::default();
        let mut inp = healthy_input();
        inp.active_leases.push(ActiveLeaseSummary {
            lease_id: "l-gpu-1".into(),
            lane: LaneKind::Gpu,
            accelerator: Accelerator::G4Blackwell,
            state: LeaseState::Active,
            rate_max_mcu_h: Accelerator::G4Blackwell.surged_rate_mcu_h(),
            reserved_mcu: MilliCu(10_948),
            release_confirmed_wall_s: None,
        });
        inp.proposed_accelerator = Accelerator::TpuV6e1;
        let dec = evaluate_admission(&policy, &inp);
        assert!(!dec.allowed);
        assert!(dec.reasons.contains(&AdmissionBlockReason::CombinedRateExceeded {
            combined_mcu_h: MilliCu(19_884),
            cap_mcu_h: MilliCu(18_000),
        }));
    }

    #[test]
    fn blocks_a100_failover_with_active_tpu_v5e1_18711_exceeds_18000() {
        let policy = AdmissionPolicy::default();
        let mut inp = healthy_input();
        inp.active_leases.push(ActiveLeaseSummary {
            lease_id: "l-tpu-1".into(),
            lane: LaneKind::Tpu,
            accelerator: Accelerator::TpuV5e1,
            state: LeaseState::Active,
            rate_max_mcu_h: Accelerator::TpuV5e1.surged_rate_mcu_h(),
            reserved_mcu: MilliCu(5_000),
            release_confirmed_wall_s: None,
        });
        inp.proposed_accelerator = Accelerator::A100_80G;
        let dec = evaluate_admission(&policy, &inp);
        assert!(!dec.allowed);
        assert!(dec.reasons.contains(&AdmissionBlockReason::CombinedRateExceeded {
            combined_mcu_h: MilliCu(18_711),
            cap_mcu_h: MilliCu(18_000),
        }));
    }

    #[test]
    fn p0_1_overrun_proof_blocks_when_960s_tail_would_dip_below_40cu_hard_cliff() {
        let policy = AdmissionPolicy::default();
        let mut inp = healthy_input();
        inp.oldest_fifo_tranche_age_days = 85; // day-83 unlocked -> floor = 40.0 CU
        inp.proposed_accelerator = Accelerator::G4Blackwell;
        inp.proposed_ttl_s = Seconds(3_600); // nominal burn = 12,880 mCU, tail_960 = 3,435 mCU, reserved = 16,315
        // Balance = 40,000 + 16,315 = 56,315 mCU. Naive check passes (56315 - 16315 == 40000),
        // BUT a 36-minute overrun at 12,880 mCU/h burns 7,728 mCU (> 3,435 tail),
        // leaving 56,315 - 12,880 - 7,728 = 35,707 mCU < 40,000 Hard Cliff!
        inp.observed_balance_mcu = MilliCu(56_315);
        let dec = evaluate_admission(&policy, &inp);
        assert!(!dec.allowed, "P0-1 overrun proof MUST reject dipping below 40.0 CU");
        assert!(
            dec.reasons.iter().any(|r| matches!(
                r,
                AdmissionBlockReason::HardCliffOverrunExposure { .. }
                    | AdmissionBlockReason::ReserveFloorBreached { .. }
            ))
        );
        assert_eq!(dec.projected_worst_case_after_overrun_mcu, MilliCu(35_707));
    }

    #[test]
    fn blocks_during_1200s_settlement_cooldown_and_stale_post_release_balance() {
        let policy = AdmissionPolicy::default();
        let mut inp = healthy_input();
        inp.last_release_confirmed_wall_s = Some(inp.now_wall_s - 600);
        let dec = evaluate_admission(&policy, &inp);
        assert!(!dec.allowed);
        assert!(dec.reasons.contains(&AdmissionBlockReason::SettlementCooldownActive {
            seconds_remaining: 600
        }));

        // After 1,200 s elapses, still blocked if balance was not refreshed AFTER release + 1,200 s.
        inp.last_release_confirmed_wall_s = Some(inp.now_wall_s - 1_500);
        inp.balance_observed_wall_s = inp.now_wall_s - 500; // observed before ready_at (now - 300)
        let dec2 = evaluate_admission(&policy, &inp);
        assert!(!dec2.allowed);
        assert!(dec2.reasons.iter().any(|r| matches!(
            r,
            AdmissionBlockReason::BalanceNotRefreshedAfterRelease { .. }
        )));
    }

    #[test]
    fn gcp_canary_allowed_and_cloud_run_gpu_blocked() {
        let policy = AdmissionPolicy::default();
        let ok = evaluate_gcp_admission(
            &policy,
            &GcpAdmissionInput {
                monthly_settled_uusd: MicroUsd::ZERO,
                monthly_reserved_in_flight_uusd: MicroUsd::ZERO,
                trailing_hour_spend_uusd: MicroUsd::ZERO,
                proposed_max_cost_uusd: MicroUsd::CANARY_ROUTE,
                owner_remaining_uusd: MicroUsd::from_cents(150).unwrap(),
                cloud_run_gpu_enabled: false,
                gce_spot_cost_uusd: MicroUsd::ZERO,
            },
        );
        assert!(ok.allowed);

        let bad = evaluate_gcp_admission(
            &policy,
            &GcpAdmissionInput {
                monthly_settled_uusd: MicroUsd::ZERO,
                monthly_reserved_in_flight_uusd: MicroUsd::ZERO,
                trailing_hour_spend_uusd: MicroUsd::ZERO,
                proposed_max_cost_uusd: MicroUsd::CANARY_ROUTE,
                owner_remaining_uusd: MicroUsd::from_cents(150).unwrap(),
                cloud_run_gpu_enabled: true,
                gce_spot_cost_uusd: MicroUsd::from_cents(10).unwrap(),
            },
        );
        assert!(!bad.allowed);
        assert!(bad.reasons.contains(&GcpBlockReason::CloudRunGpuForbidden));
        assert!(bad.reasons.contains(&GcpBlockReason::GceSpotForbidden));
    }

    #[test]
    fn floor_300_matrix_sweep_never_breaches_hard_cliff() {
        let policy = AdmissionPolicy::default();
        let mut cases = 0usize;
        for &age in &[1u16, 45, 82, 83, 89] {
            for &bal_cu in &[39i64, 40, 50, 80, 95, 120, 200, 500, 920, 1000] {
                for &acc in &Accelerator::ALL {
                    for &ttl in &[600u64, 2_100] {
                        cases += 1;
                        let mut inp = healthy_input();
                        inp.oldest_fifo_tranche_age_days = age;
                        inp.observed_balance_mcu = MilliCu::from_cu_exact(bal_cu).unwrap();
                        inp.proposed_accelerator = acc;
                        inp.proposed_ttl_s = Seconds(ttl);
                        inp.owner_remaining_mcu = MilliCu(1_000_000);
                        let dec = evaluate_admission(&policy, &inp);
                        if dec.allowed {
                            assert!(
                                dec.projected_worst_case_after_overrun_mcu >= policy.hard_cliff_mcu,
                                "allowed case breached hard cliff: age={age} bal={bal_cu} acc={acc:?} ttl={ttl}"
                            );
                        }
                    }
                }
            }
        }
        // 5 * 10 * 5 * 2 = 500 >= 300 floor checks
        assert!(cases >= 300);
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::*;

    const NOW: i64 = 1_796_000_000;
    const ALICE: &str = "subject-alice";
    const BOB: &str = "subject-bob";
    const HASH: &str = "diagnostic-hash";

    fn hardware(accelerator: Accelerator) -> HardwareSpecKey {
        HardwareSpecKey::from_accelerator(accelerator)
    }

    fn interactive(accelerator: Accelerator) -> RuntimeAdmissionInput {
        RuntimeAdmissionInput {
            now_wall_s: NOW,
            observed_balance_mcu: MilliCu(1_400_000),
            balance_observed_wall_s: NOW - 10,
            expiring_tranche_mcu: MilliCu::ZERO,
            oldest_fifo_tranche_age_days: 30,
            unsettled_delayed_charges_mcu: MilliCu::ZERO,
            active_leases: vec![],
            last_release_confirmed_wall_s: None,
            reconciliation_pending: false,
            cap_scope: CapScope::Global,
            verified_subject_id: Some(ALICE.to_string()),
            owner_id: "ultra-cockpit".to_string(),
            hardware_key: hardware(accelerator),
            workload: WorkloadProfile::InteractiveCompute,
            reservation_rate_mcu_h: accelerator.surged_rate_mcu_h(),
            proposed_ttl_s: Seconds(1_200),
            requested_tail_s: None,
            latest_check_succeeded: true,
            runtimes_listed_count: Some(0),
            active_assignments: 0,
            live_rate_mcu_h: MilliCu::ZERO,
            check_reliability_ok: true,
            owner_remaining_mcu: MilliCu(50_000),
            subject_early_remaining_mcu: MilliCu(920_000),
            gates_g1_g3_passed: false,
            workload_gates_current: true,
            calibration_approval: None,
            diagnostic_sha256: None,
        }
    }

    /// Calibration C1: one L4, 1,200 s, reserved at the full 18 CU/h cap.
    fn c1() -> RuntimeAdmissionInput {
        let mut input = interactive(Accelerator::L4Ada);
        input.workload = WorkloadProfile::Calibration;
        input.reservation_rate_mcu_h = MilliCu(18_000);
        input.workload_gates_current = false;
        input.diagnostic_sha256 = Some(HASH.to_string());
        input.calibration_approval = Some(CalibrationApprovalSpec {
            approval_id: "approval-1".to_string(),
            verified_subject_id: ALICE.to_string(),
            owner_id: "ultra-cockpit".to_string(),
            hardware_key: hardware(Accelerator::L4Ada),
            diagnostic_sha256: HASH.to_string(),
            max_ttl_s: Seconds(1_200),
            max_reservation_mcu: MilliCu(33_000),
            expires_wall_s: NOW + 600,
        });
        input
    }

    fn lease(id: &str, subject: Option<&str>, accelerator: Accelerator) -> RuntimeLeaseSummary {
        RuntimeLeaseSummary {
            lease_id: id.to_string(),
            verified_subject_id: subject.map(str::to_string),
            lane: accelerator.lane(),
            hardware_key: hardware(accelerator),
            state: LeaseState::Active,
            rate_max_mcu_h: accelerator.surged_rate_mcu_h(),
            reserved_mcu: MilliCu(10_000),
            release_confirmed_wall_s: None,
        }
    }

    fn production(input: &RuntimeAdmissionInput) -> RuntimeAdmissionDecision {
        evaluate_runtime_admission(&AdmissionPolicy::default(), input)
    }

    fn calibration(input: &RuntimeAdmissionInput) -> RuntimeAdmissionDecision {
        evaluate_calibration(&AdmissionPolicy::default(), input)
    }

    fn assert_calibration_blocks(
        mutate: impl FnOnce(&mut RuntimeAdmissionInput),
        expected: AdmissionBlockReason,
    ) {
        let mut input = c1();
        mutate(&mut input);
        let decision = calibration(&input);
        assert!(!decision.allowed);
        assert!(
            decision.reasons.contains(&expected),
            "expected {expected:?}, got {:?}",
            decision.reasons
        );
    }

    fn mismatch(field: &str) -> AdmissionBlockReason {
        AdmissionBlockReason::CalibrationApprovalMismatch {
            field: field.to_string(),
        }
    }

    #[test]
    fn c1_reserves_exactly_33_000_mcu_and_leaves_no_rate_capacity() {
        let decision = calibration(&c1());
        assert!(decision.allowed, "{:?}", decision.reasons);
        assert_eq!(decision.proposed_reserved_mcu, MilliCu(33_000));
        assert_eq!(decision.effective_tail_s, Seconds(5_400));
        assert_eq!(decision.combined_rate_mcu_h, MilliCu(18_000));
        assert_eq!(decision.remaining_rate_capacity_mcu_h, MilliCu::ZERO);
        assert_eq!(decision.overrun_exposure_mcu, MilliCu::ZERO);
    }

    #[test]
    fn calibration_keeps_the_long_tail_after_g1_to_g3_pass() {
        let mut input = c1();
        input.gates_g1_g3_passed = true;
        input.requested_tail_s = Some(Seconds(960));
        let decision = calibration(&input);
        assert_eq!(decision.effective_tail_s, Seconds(5_400));
        assert_eq!(decision.proposed_reserved_mcu, MilliCu(33_000));
    }

    #[test]
    fn calibration_needs_a_known_idle_account() {
        use AdmissionBlockReason as R;
        assert_calibration_blocks(
            |i| i.runtimes_listed_count = None,
            R::RuntimeInventoryUnknown,
        );
        assert_calibration_blocks(
            |i| i.runtimes_listed_count = Some(1),
            R::RuntimesPresent {
                listed: 1,
                assignments: 0,
            },
        );
        assert_calibration_blocks(
            |i| i.active_assignments = 1,
            R::RuntimesPresent {
                listed: 0,
                assignments: 1,
            },
        );
        assert_calibration_blocks(
            |i| i.live_rate_mcu_h = MilliCu(1),
            R::LiveRateNotZero {
                live_rate_mcu_h: MilliCu(1),
            },
        );
        assert_calibration_blocks(|i| i.latest_check_succeeded = false, R::LatestCheckFailed);
        assert_calibration_blocks(|i| i.check_reliability_ok = false, R::CheckReliabilityLow);
        assert_calibration_blocks(
            |i| i.balance_observed_wall_s = NOW - 61,
            R::StaleBalanceObservation {
                age_s: 61,
                max_age_s: 60,
            },
        );
        assert_calibration_blocks(
            |i| i.balance_observed_wall_s = NOW + 1,
            R::StaleBalanceObservation {
                age_s: -1,
                max_age_s: 60,
            },
        );
        let mut at_limit = c1();
        at_limit.balance_observed_wall_s = NOW - 60;
        assert!(calibration(&at_limit).allowed);
    }

    #[test]
    fn calibration_approval_opens_only_what_it_names() {
        use AdmissionBlockReason as R;
        assert_calibration_blocks(
            |i| i.calibration_approval = None,
            R::CalibrationApprovalMissing,
        );
        assert_calibration_blocks(
            |i| i.now_wall_s = NOW + 600,
            R::CalibrationApprovalExpired {
                expires_wall_s: NOW + 600,
            },
        );
        assert_calibration_blocks(
            |i| i.hardware_key = hardware(Accelerator::TpuV5e1),
            mismatch("hardware_key"),
        );
        assert_calibration_blocks(
            |i| i.verified_subject_id = Some(BOB.to_string()),
            mismatch("verified_subject_id"),
        );
        assert_calibration_blocks(|i| i.owner_id = "other".to_string(), mismatch("owner_id"));
        assert_calibration_blocks(
            |i| i.diagnostic_sha256 = Some("other".to_string()),
            mismatch("diagnostic_sha256"),
        );
        assert_calibration_blocks(
            |i| i.diagnostic_sha256 = None,
            mismatch("diagnostic_sha256"),
        );
        assert_calibration_blocks(
            |i| i.proposed_ttl_s = Seconds(1_201),
            R::CalibrationTtlExceeded {
                ttl_s: Seconds(1_201),
                max_ttl_s: Seconds(1_200),
            },
        );
        assert_calibration_blocks(
            |i| i.requested_tail_s = Some(Seconds(5_401)),
            R::CalibrationReservationExceeded {
                needed_mcu: MilliCu(33_005),
                max_mcu: MilliCu(33_000),
            },
        );
    }

    #[test]
    fn calibration_keeps_the_common_protections() {
        use AdmissionBlockReason as R;
        assert_calibration_blocks(
            |i| i.reservation_rate_mcu_h = MilliCu(2_588),
            R::CalibrationRateNotAtCap {
                rate_mcu_h: MilliCu(2_588),
                cap_mcu_h: MilliCu(18_000),
            },
        );
        assert_calibration_blocks(
            |i| i.workload = WorkloadProfile::InteractiveCompute,
            R::ProfileNotAdmissible {
                workload: WorkloadProfile::InteractiveCompute,
            },
        );
        assert_calibration_blocks(|i| i.verified_subject_id = None, R::SubjectUnverified);
        assert_calibration_blocks(
            |i| i.verified_subject_id = Some(String::new()),
            R::SubjectUnverified,
        );
        assert_calibration_blocks(
            |i| i.owner_remaining_mcu = MilliCu(32_999),
            R::OwnerQuotaExceeded {
                needed_mcu: MilliCu(33_000),
                remaining_mcu: MilliCu(32_999),
            },
        );
        assert_calibration_blocks(
            |i| i.subject_early_remaining_mcu = MilliCu(32_999),
            R::SubjectEarlyCeilingExceeded {
                needed_mcu: MilliCu(33_000),
                remaining_mcu: MilliCu(32_999),
            },
        );
        let cpu = HardwareSpecKey::parse_canonical("VARIANT_CPU/NONE/SHAPE_STANDARD").unwrap();
        assert_calibration_blocks(
            |i| i.hardware_key = cpu.clone(),
            R::UnsupportedHardware {
                hardware_key: cpu.canonical_key(),
            },
        );
        let mut poor = c1();
        poor.observed_balance_mcu = MilliCu(100_000);
        assert!(
            calibration(&poor)
                .reasons
                .iter()
                .any(|r| matches!(r, R::ReserveFloorBreached { .. }))
        );
        let mut recent = c1();
        recent.last_release_confirmed_wall_s = Some(NOW - 600);
        assert!(
            calibration(&recent)
                .reasons
                .contains(&R::SettlementCooldownActive {
                    seconds_remaining: 600
                })
        );
    }

    #[test]
    fn production_refuses_the_profiles_that_do_not_allocate() {
        for workload in [
            WorkloadProfile::AccountMonitor,
            WorkloadProfile::Calibration,
        ] {
            let mut input = interactive(Accelerator::L4Ada);
            input.workload = workload;
            assert_eq!(
                production(&input).reasons,
                vec![AdmissionBlockReason::ProfileNotAdmissible { workload }]
            );
        }
        for workload in [
            WorkloadProfile::InteractiveCompute,
            WorkloadProfile::SupervisedExecution,
            WorkloadProfile::UnattendedExecution,
            WorkloadProfile::ExternalStorage,
            WorkloadProfile::AgentExecution,
        ] {
            let mut input = interactive(Accelerator::L4Ada);
            input.workload = workload;
            assert!(production(&input).allowed);
            input.workload_gates_current = false;
            assert_eq!(
                production(&input).reasons,
                vec![AdmissionBlockReason::GatesNotCurrent]
            );
        }
    }

    #[test]
    fn profiles_name_their_gates_and_leave_g4_for_attach() {
        use WorkloadProfile as P;
        assert_eq!(P::InteractiveCompute.pre_create_gates(), ["G1", "G11"]);
        assert_eq!(
            P::UnattendedExecution.pre_create_gates(),
            ["G1", "G3", "G11"]
        );
        assert!(P::ExternalStorage.pre_create_gates().contains(&"G5"));
        assert!(P::AgentExecution.pre_create_gates().contains(&"G8"));
        assert!(P::AccountMonitor.pre_create_gates().is_empty());
        for profile in [
            P::AccountMonitor,
            P::InteractiveCompute,
            P::SupervisedExecution,
            P::UnattendedExecution,
            P::ExternalStorage,
            P::AgentExecution,
            P::Calibration,
        ] {
            for gate in ["G4", "G7", "G10", "G12"] {
                assert!(!profile.pre_create_gates().contains(&gate));
            }
        }
        assert!(P::InteractiveCompute.requires_attach_g4());
        assert!(!P::Calibration.requires_attach_g4());
        assert!(!P::AccountMonitor.requires_attach_g4());
    }

    #[test]
    fn g4_attach_check_needs_a_pass_for_a_known_image() {
        assert_eq!(evaluate_attach_g4(true, Some("image-7")), Ok(()));
        assert_eq!(
            evaluate_attach_g4(false, Some("image-7")),
            Err(AdmissionBlockReason::AttachGateNotPassed {
                image_version: "image-7".to_string()
            })
        );
        for image in [None, Some("")] {
            assert_eq!(
                evaluate_attach_g4(true, image),
                Err(AdmissionBlockReason::ImageVersionUnknown)
            );
        }
    }

    #[test]
    fn production_unknown_values_block() {
        let mut input = interactive(Accelerator::L4Ada);
        input.reservation_rate_mcu_h = MilliCu::ZERO;
        input.runtimes_listed_count = None;
        input.latest_check_succeeded = false;
        input.check_reliability_ok = false;
        let reasons = production(&input).reasons;
        for expected in [
            AdmissionBlockReason::UnknownReservationRate {
                rate_mcu_h: MilliCu::ZERO,
            },
            AdmissionBlockReason::RuntimeInventoryUnknown,
            AdmissionBlockReason::LatestCheckFailed,
            AdmissionBlockReason::CheckReliabilityLow,
        ] {
            assert!(reasons.contains(&expected), "{expected:?}");
        }
        input.reservation_rate_mcu_h = MilliCu(-18_000);
        assert!(!production(&input).allowed);
    }

    #[test]
    fn production_admits_a_tpu_beside_a_running_gpu_without_double_counting() {
        let mut input = interactive(Accelerator::TpuV5e1);
        input.active_leases = vec![lease("gpu", Some(ALICE), Accelerator::G4Blackwell)];
        input.runtimes_listed_count = Some(1);
        input.active_assignments = 1;
        input.live_rate_mcu_h = MilliCu(12_880);
        let decision = production(&input);
        assert!(decision.allowed, "{:?}", decision.reasons);
        assert_eq!(decision.combined_rate_mcu_h, MilliCu(16_434));
        assert_eq!(decision.remaining_rate_capacity_mcu_h, MilliCu(1_566));
    }

    #[test]
    fn external_consumption_counts_toward_the_cap() {
        let mut input = interactive(Accelerator::TpuV6e1);
        input.live_rate_mcu_h = MilliCu(12_880);
        let decision = production(&input);
        assert!(
            decision
                .reasons
                .contains(&AdmissionBlockReason::CombinedRateExceeded {
                    combined_mcu_h: MilliCu(19_884),
                    cap_mcu_h: MilliCu(18_000),
                })
        );
    }

    #[test]
    fn a_lease_without_a_confirmed_runtime_hides_no_external_consumption() {
        for state in [LeaseState::Reserved, LeaseState::Starting] {
            let mut input = interactive(Accelerator::TpuV5e1);
            let mut pending = lease("pending", Some(ALICE), Accelerator::L4Ada);
            pending.state = state;
            input.active_leases = vec![pending];
            input.runtimes_listed_count = Some(1);
            input.active_assignments = 1;
            input.live_rate_mcu_h = MilliCu(12_880);
            let decision = production(&input);
            assert!(
                decision
                    .reasons
                    .contains(&AdmissionBlockReason::CombinedRateExceeded {
                        combined_mcu_h: MilliCu(19_022),
                        cap_mcu_h: MilliCu(18_000),
                    }),
                "{state:?}: {:?}",
                decision.reasons
            );
        }
    }

    #[test]
    fn production_refuses_a_missing_subject_in_both_scopes() {
        for scope in [CapScope::Global, CapScope::PerVerifiedSubject] {
            for subject in [None, Some(String::new())] {
                let mut input = interactive(Accelerator::L4Ada);
                input.cap_scope = scope;
                input.verified_subject_id = subject;
                assert_eq!(
                    production(&input).reasons,
                    vec![AdmissionBlockReason::SubjectUnverified]
                );
            }
        }
    }

    #[test]
    fn production_tail_shortens_only_after_g1_to_g3_pass() {
        let mut input = interactive(Accelerator::L4Ada);
        assert_eq!(production(&input).effective_tail_s, Seconds(5_400));
        input.gates_g1_g3_passed = true;
        assert_eq!(production(&input).effective_tail_s, Seconds(960));
    }

    #[test]
    fn global_scope_shares_one_cap_and_subject_scope_does_not() {
        let mut input = interactive(Accelerator::L4Ada);
        input.verified_subject_id = Some(BOB.to_string());
        input.active_leases = vec![lease("alice-gpu", Some(ALICE), Accelerator::G4Blackwell)];
        let lane_taken = AdmissionBlockReason::LaneOccupied {
            lane: LaneKind::Gpu,
            existing_lease_id: "alice-gpu".to_string(),
        };
        assert!(production(&input).reasons.contains(&lane_taken));
        input.cap_scope = CapScope::PerVerifiedSubject;
        let decision = production(&input);
        assert!(decision.allowed, "{:?}", decision.reasons);
        assert_eq!(decision.combined_rate_mcu_h, MilliCu(2_588));

        input.hardware_key = hardware(Accelerator::TpuV6e1);
        input.reservation_rate_mcu_h = Accelerator::TpuV6e1.surged_rate_mcu_h();
        assert!(production(&input).allowed);
        input.cap_scope = CapScope::Global;
        assert!(
            production(&input)
                .reasons
                .contains(&AdmissionBlockReason::CombinedRateExceeded {
                    combined_mcu_h: MilliCu(19_884),
                    cap_mcu_h: MilliCu(18_000),
                })
        );
    }

    #[test]
    fn a_subject_cannot_exceed_its_own_cap_and_unknown_owners_count_for_all() {
        for owner in [Some(ALICE), Some(""), None] {
            for scope in [CapScope::Global, CapScope::PerVerifiedSubject] {
                let mut input = interactive(Accelerator::L4Ada);
                input.cap_scope = scope;
                input.active_leases = vec![lease("gpu", owner, Accelerator::G4Blackwell)];
                assert!(
                    production(&input)
                        .reasons
                        .iter()
                        .any(|r| matches!(r, AdmissionBlockReason::LaneOccupied { .. })),
                    "owner={owner:?} scope={scope:?}"
                );
            }
        }
    }

    #[test]
    fn only_leases_of_the_same_account_reduce_its_balance() {
        let mut input = interactive(Accelerator::TpuV5e1);
        let mut gpu = lease("gpu", Some(BOB), Accelerator::L4Ada);
        gpu.state = LeaseState::ReleaseConfirmed;
        gpu.release_confirmed_wall_s = Some(NOW - 100);
        input.active_leases = vec![gpu];
        let other = production(&input);
        assert!(other.allowed, "{:?}", other.reasons);

        input.active_leases[0].verified_subject_id = Some(ALICE.to_string());
        let own = production(&input);
        assert_eq!(
            other.projected_post_admission_mcu.0 - own.projected_post_admission_mcu.0,
            10_000
        );
        assert!(
            own.reasons
                .contains(&AdmissionBlockReason::SettlementCooldownActive {
                    seconds_remaining: 1_100
                })
        );
    }

    #[test]
    fn an_unresolved_lease_blocks_every_request_that_shares_its_cap() {
        let mut input = interactive(Accelerator::TpuV5e1);
        input.active_leases = vec![lease("gpu", Some(BOB), Accelerator::L4Ada)];
        input.active_leases[0].state = LeaseState::Unknown;
        let held = AdmissionBlockReason::UnresolvedLeaseState {
            lease_id: "gpu".to_string(),
            state: LeaseState::Unknown,
        };
        assert!(production(&input).reasons.contains(&held));
        input.cap_scope = CapScope::PerVerifiedSubject;
        assert!(production(&input).allowed);
    }

    #[test]
    fn voided_and_released_leases_hold_nothing() {
        let mut input = interactive(Accelerator::L4Ada);
        let empty = production(&input);
        for state in [LeaseState::Voided, LeaseState::Released] {
            let mut old = lease("old", Some(ALICE), Accelerator::G4Blackwell);
            old.state = state;
            input.active_leases = vec![old];
            assert_eq!(production(&input), empty, "{state:?}");
        }
    }

    #[test]
    fn legacy_admission_counts_settling_leases_and_refuses_replacement() {
        let mut input = AdmissionInput {
            now_wall_s: NOW,
            observed_balance_mcu: MilliCu(750_000),
            balance_observed_wall_s: NOW - 10,
            expiring_tranche_mcu: MilliCu::ZERO,
            oldest_fifo_tranche_age_days: 30,
            unsettled_delayed_charges_mcu: MilliCu::ZERO,
            active_leases: vec![ActiveLeaseSummary {
                lease_id: "gpu".to_string(),
                lane: LaneKind::Gpu,
                accelerator: Accelerator::G4Blackwell,
                state: LeaseState::Settling,
                rate_max_mcu_h: MilliCu(12_880),
                reserved_mcu: MilliCu(10_000),
                release_confirmed_wall_s: None,
            }],
            last_release_confirmed_wall_s: None,
            reconciliation_pending: false,
            gates_g1_g3_passed: true,
            all_12_gates_current: true,
            proposed_accelerator: Accelerator::TpuV6e1,
            proposed_ttl_s: Seconds(1_200),
            requested_tail_s: None,
            owner_remaining_mcu: MilliCu(100_000),
            replacing_lease_id: None,
        };
        let over_cap = AdmissionBlockReason::CombinedRateExceeded {
            combined_mcu_h: MilliCu(19_884),
            cap_mcu_h: MilliCu(18_000),
        };
        let decision = evaluate_admission(&AdmissionPolicy::default(), &input);
        assert_eq!(decision.reasons, vec![over_cap.clone()]);

        input.replacing_lease_id = Some("gpu".to_string());
        input.proposed_accelerator = Accelerator::L4Ada;
        let decision = evaluate_admission(&AdmissionPolicy::default(), &input);
        for expected in [
            AdmissionBlockReason::FailoverReplacementUnsupported,
            AdmissionBlockReason::LaneOccupied {
                lane: LaneKind::Gpu,
                existing_lease_id: "gpu".to_string(),
            },
        ] {
            assert!(decision.reasons.contains(&expected), "{expected:?}");
        }
    }

    #[test]
    fn v2_matrix_never_admits_past_the_cap_or_the_hard_cliff() {
        let policy = AdmissionPolicy::default();
        let mut admitted = 0_usize;
        for balance_cu in [39_i64, 40, 80, 95, 120, 500, 1_400] {
            for existing in Accelerator::ALL {
                for proposed in Accelerator::ALL {
                    for scope in [CapScope::Global, CapScope::PerVerifiedSubject] {
                        let mut input = interactive(proposed);
                        input.cap_scope = scope;
                        input.observed_balance_mcu = MilliCu(balance_cu * 1_000);
                        input.active_leases = vec![lease("old", Some(ALICE), existing)];
                        let decision = evaluate_runtime_admission(&policy, &input);
                        if !decision.allowed {
                            continue;
                        }
                        admitted += 1;
                        assert_ne!(existing.lane(), proposed.lane());
                        assert!(decision.combined_rate_mcu_h <= policy.max_combined_rate_mcu_h);
                        assert!(
                            decision.projected_worst_case_after_overrun_mcu
                                >= policy.hard_cliff_mcu
                        );
                    }
                }
            }
        }
        assert!(admitted > 0);
    }
}
