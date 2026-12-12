use serde::{Deserialize, Serialize};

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
    let mut reasons = Vec::new();

    if input.proposed_ttl_s.0 == 0 {
        reasons.push(AdmissionBlockReason::ZeroTtlRejected);
    }

    if input.reconciliation_pending {
        reasons.push(AdmissionBlockReason::ReconciliationPending);
    }

    if !input.all_12_gates_current {
        reasons.push(AdmissionBlockReason::GatesNotCurrent);
    }

    let balance_age = input.now_wall_s.saturating_sub(input.balance_observed_wall_s);
    if balance_age < 0 || (balance_age as u64) > policy.max_balance_age_s.0 {
        reasons.push(AdmissionBlockReason::StaleBalanceObservation {
            age_s: balance_age,
            max_age_s: policy.max_balance_age_s.0,
        });
    }

    // Check settlement cooldown and post-release balance refresh.
    let mut latest_release = input.last_release_confirmed_wall_s;
    for lease in &input.active_leases {
        if lease.state.blocks_new_admission() {
            reasons.push(AdmissionBlockReason::UnresolvedLeaseState {
                lease_id: lease.lease_id.clone(),
                state: lease.state,
            });
        }
        if let Some(rel) = lease.release_confirmed_wall_s {
            latest_release = Some(match latest_release {
                Some(prev) => prev.max(rel),
                None => rel,
            });
        }
    }

    if let Some(rel_wall) = latest_release {
        let ready_at = rel_wall.saturating_add(policy.settle_cooldown_s.0 as i64);
        if input.now_wall_s < ready_at {
            reasons.push(AdmissionBlockReason::SettlementCooldownActive {
                seconds_remaining: ready_at - input.now_wall_s,
            });
        }
        if input.balance_observed_wall_s < ready_at {
            reasons.push(AdmissionBlockReason::BalanceNotRefreshedAfterRelease {
                release_wall_s: rel_wall,
                balance_wall_s: input.balance_observed_wall_s,
            });
        }
    }

    // Effective tail_s: 5,400 s pre-G1-G3, >= 960 s post-G1-G3.
    let min_tail = if input.gates_g1_g3_passed {
        policy.min_post_gate_tail_s
    } else {
        policy.pre_gate_tail_s
    };
    let effective_tail_s = Seconds(
        input
            .requested_tail_s
            .map(|t| t.0.max(min_tail.0))
            .unwrap_or(min_tail.0),
    );

    // Count lanes and sum rates/reservations excluding any lease explicitly being replaced
    // (failover must still respect A100 + TPU combined rate!).
    let proposed_lane = input.proposed_accelerator.lane();
    let proposed_rate = input.proposed_accelerator.surged_rate_mcu_h();
    let mut gpu_count: u8 = if proposed_lane == LaneKind::Gpu { 1 } else { 0 };
    let mut tpu_count: u8 = if proposed_lane == LaneKind::Tpu { 1 } else { 0 };
    let mut combined_rate = proposed_rate;
    let mut active_reserved_sum = MilliCu::ZERO;

    for lease in &input.active_leases {
        let is_replaced = input
            .replacing_lease_id
            .as_deref()
            .is_some_and(|id| id == lease.lease_id);
        if !lease.state.occupies_lane() {
            continue;
        }
        if !is_replaced {
            if lease.lane == proposed_lane {
                reasons.push(AdmissionBlockReason::LaneOccupied {
                    lane: proposed_lane,
                    existing_lease_id: lease.lease_id.clone(),
                });
            }
            match lease.lane {
                LaneKind::Gpu => gpu_count = gpu_count.saturating_add(1),
                LaneKind::Tpu => tpu_count = tpu_count.saturating_add(1),
            }
            if lease.state.potentially_burning() {
                match combined_rate.checked_add(lease.rate_max_mcu_h) {
                    Ok(v) => combined_rate = v,
                    Err(e) => reasons.push(AdmissionBlockReason::ArithmeticError(e.to_string())),
                }
            }
        }
        if lease.state.holds_reservation() {
            match active_reserved_sum.checked_add(lease.reserved_mcu) {
                Ok(v) => active_reserved_sum = v,
                Err(e) => reasons.push(AdmissionBlockReason::ArithmeticError(e.to_string())),
            }
        }
    }

    if gpu_count > policy.max_gpu_lanes {
        // Already pushed LaneOccupied if existing GPU lease was present.
    }
    if tpu_count > policy.max_tpu_lanes {
        // Already pushed LaneOccupied if existing TPU lease was present.
    }

    if combined_rate > policy.max_combined_rate_mcu_h {
        reasons.push(AdmissionBlockReason::CombinedRateExceeded {
            combined_mcu_h: combined_rate,
            cap_mcu_h: policy.max_combined_rate_mcu_h,
        });
    }

    let proposed_reserved_mcu =
        match checked_reserved_mcu(proposed_rate, input.proposed_ttl_s, effective_tail_s) {
            Ok(v) => v,
            Err(e) => {
                reasons.push(AdmissionBlockReason::ArithmeticError(e.to_string()));
                MilliCu::ZERO
            }
        };

    if proposed_reserved_mcu > input.owner_remaining_mcu {
        reasons.push(AdmissionBlockReason::OwnerQuotaExceeded {
            needed_mcu: proposed_reserved_mcu,
            remaining_mcu: input.owner_remaining_mcu,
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
        match checked_reserved_mcu(proposed_rate, Seconds(0), effective_tail_s) {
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
    let total_w_mcu = match input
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
    let soft_buffer = if input.oldest_fifo_tranche_age_days >= policy.fifo_unlock_age_days {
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
        let b_minus_e = input.observed_balance_mcu.checked_sub(input.expiring_tranche_mcu)?;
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
        checked_reserved_mcu(proposed_rate, input.proposed_ttl_s, Seconds(0)).unwrap_or(MilliCu::ZERO);
    let projected_worst_case_after_overrun_mcu = input
        .observed_balance_mcu
        .0
        .saturating_sub(input.expiring_tranche_mcu.0)
        .saturating_sub(active_reserved_sum.0)
        .saturating_sub(input.unsettled_delayed_charges_mcu.0)
        .saturating_sub(nominal_burn_mcu.0)
        .saturating_sub(worst_case_overrun_total.0);
    let projected_worst_case_after_overrun_mcu = MilliCu(projected_worst_case_after_overrun_mcu);

    if projected_worst_case_after_overrun_mcu < policy.hard_cliff_mcu {
        reasons.push(AdmissionBlockReason::HardCliffOverrunExposure {
            worst_case_balance_after_overrun_mcu: projected_worst_case_after_overrun_mcu,
            hard_cliff_mcu: policy.hard_cliff_mcu,
        });
    }

    AdmissionDecision {
        allowed: reasons.is_empty(),
        effective_tail_s,
        proposed_reserved_mcu,
        combined_rate_mcu_h: combined_rate,
        overrun_exposure_mcu: total_w_mcu,
        required_floor_mcu,
        projected_post_admission_mcu,
        projected_worst_case_after_overrun_mcu,
        reasons,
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
