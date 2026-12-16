//! Conservative unit conversion, G11 rate calibration and monthly settlement attribution.
//!
//! Each rounding direction makes admission stricter: a balance rounds down, a rate rounds up.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::units::MilliCu;

/// Minimum G11 sample duration.
pub const G11_MIN_DURATION_S: u64 = 600;
/// G11 safety margin in percent: the calibrated rate is 115 % of the highest observed rate.
pub const G11_MARGIN_PCT: u128 = 115;

#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
pub enum DomainMathError {
    #[error("value is not finite")]
    NonFinite,
    #[error("negative value not permitted")]
    Negative,
    #[error("integer overflow")]
    Overflow,
    /// The balance went up. A credit grant or refund hides the consumption, so nothing settles.
    #[error("observed delta {observed_delta_mcu} mCU is negative (deposit or refund)")]
    BalanceIncreased { observed_delta_mcu: i64 },
    #[error("lease {lease_id} has a negative estimated burn")]
    NegativeEstimate { lease_id: String },
    #[error("estimated burn without any active duration")]
    EstimateWithoutActiveDuration,
}

/// Convert a provider balance in CU to mCU. Rounds down.
pub fn floor_cu_to_mcu(cu: f64) -> Result<MilliCu, DomainMathError> {
    let (milli, _) = split_milli(cu)?;
    Ok(MilliCu(milli))
}

/// Convert a provider rate in CU/h to mCU/h. Rounds up.
pub fn ceil_rate_to_mcu_h(rate_cu_h: f64) -> Result<MilliCu, DomainMathError> {
    let (milli, has_remainder) = split_milli(rate_cu_h)?;
    milli
        .checked_add(i64::from(has_remainder))
        .map(MilliCu)
        .ok_or(DomainMathError::Overflow)
}

/// Split a non-negative value into whole thousandths and "a smaller part remains".
///
/// The digits come from the shortest decimal that round-trips to the same `f64`, which `{}`
/// prints without an exponent. `1.001` therefore gives 1001, where `floor(1.001 * 1000.0)`
/// gives 1000.
fn split_milli(value: f64) -> Result<(i64, bool), DomainMathError> {
    if !value.is_finite() {
        return Err(DomainMathError::NonFinite);
    }
    if value < 0.0 {
        return Err(DomainMathError::Negative);
    }
    // `-0.0` passes the check above and prints with a sign.
    if value == 0.0 {
        return Ok((0, false));
    }
    let text = value.to_string();
    let (whole, fraction) = text.split_once('.').unwrap_or((text.as_str(), ""));
    let thousandths = fraction.bytes().chain(std::iter::repeat(b'0')).take(3);
    let mut milli: i64 = 0;
    for digit in whole.bytes().chain(thousandths) {
        milli = milli
            .checked_mul(10)
            .and_then(|m| m.checked_add(i64::from(digit - b'0')))
            .ok_or(DomainMathError::Overflow)?;
    }
    let has_remainder = fraction.bytes().skip(3).any(|digit| digit != b'0');
    Ok((milli, has_remainder))
}

#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
pub enum G11Error {
    #[error("sample of {duration_s} s is shorter than {min_duration_s} s")]
    TooShort {
        duration_s: u64,
        min_duration_s: u64,
    },
    #[error("other account activity during the sample")]
    ExternalActivityDetected,
    #[error("balance increased during the sample")]
    BalanceAnomaly,
    #[error("observed rate is negative")]
    NegativeRate,
    #[error("no rate and no balance change observed")]
    Inconclusive,
    #[error("integer overflow")]
    Overflow,
}

/// Calibrated G11 rate: `ceil(max(observed_rate_max, delta_rate) * 115 / 100)`, in mCU/h.
///
/// `delta_rate = ceil(settled_delta_mcu * 3600 / duration_s)` is the hourly rate that the
/// balance change implies. A positive `settled_delta_mcu` is consumption.
pub fn compute_g11_calibrated_rate(
    duration_s: u64,
    observed_rate_max_mcu_h: MilliCu,
    settled_delta_mcu: i64,
    external_activity: bool,
    balance_increased: bool,
) -> Result<MilliCu, G11Error> {
    if duration_s < G11_MIN_DURATION_S {
        return Err(G11Error::TooShort {
            duration_s,
            min_duration_s: G11_MIN_DURATION_S,
        });
    }
    if external_activity {
        return Err(G11Error::ExternalActivityDetected);
    }
    if balance_increased || settled_delta_mcu < 0 {
        return Err(G11Error::BalanceAnomaly);
    }
    let observed = u128::try_from(observed_rate_max_mcu_h.0).map_err(|_| G11Error::NegativeRate)?;
    let delta = u128::from(settled_delta_mcu.unsigned_abs());
    if observed == 0 && delta == 0 {
        return Err(G11Error::Inconclusive);
    }
    // At most `i64::MAX * 3600 * 115`, far inside `u128`.
    let delta_rate = (delta * 3_600).div_ceil(u128::from(duration_s));
    let calibrated = (observed.max(delta_rate) * G11_MARGIN_PCT).div_ceil(100);
    i64::try_from(calibrated)
        .map(MilliCu)
        .map_err(|_| G11Error::Overflow)
}

/// One measured burn sample of one runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct G11Sample {
    /// Verified time for which the runtime ran, from its first sighting. The time that the
    /// provider needed to create it does not count.
    pub active_s: u64,
    /// Time from the first sighting to the end of the balance change. At least `active_s`.
    pub window_s: u64,
    /// Balance decrease over the window. A negative value is an increase.
    pub delta_mcu: i64,
    /// Highest live rate of a reading while the runtime was up that no other runtime shared.
    pub live_rate_max_mcu_h: MilliCu,
    /// Another runtime used the account in the window, so no balance change belongs to this one
    /// alone.
    pub external_activity: bool,
    /// The balance rose between two consecutive readings.
    pub balance_increased: bool,
}

/// What one burn sample says about G11.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum G11Verdict {
    /// The sample proves this calibrated rate.
    Proven(MilliCu),
    /// The runtime burned faster than its planned maximum.
    Exceeded(MilliCu),
    /// The balance rose, so the balance change proves nothing.
    Inconclusive,
    /// Too short, shared with another runtime, or without consumption.
    NotMeasurable,
}

/// The one rule for a G11 sample. `planned_max_mcu_h` is the rate that a production lease
/// reserved for; a calibration has none, because it measures the rate.
///
/// A live rate above the plan counts at once, also after a reading that another runtime shared:
/// the sample holds only the rates of readings that no other runtime shared. All other results
/// need [`G11_MIN_DURATION_S`] of verified run time.
pub fn evaluate_g11_sample(sample: &G11Sample, planned_max_mcu_h: Option<MilliCu>) -> G11Verdict {
    let above_plan = |rate: MilliCu| planned_max_mcu_h.is_some_and(|max| rate > max);
    if above_plan(sample.live_rate_max_mcu_h) {
        return G11Verdict::Exceeded(sample.live_rate_max_mcu_h);
    }
    if sample.external_activity {
        return G11Verdict::NotMeasurable;
    }
    if sample.active_s < G11_MIN_DURATION_S {
        return G11Verdict::NotMeasurable;
    }
    if sample.balance_increased || sample.delta_mcu < 0 {
        return G11Verdict::Inconclusive;
    }
    if sample.delta_mcu == 0 {
        return G11Verdict::NotMeasurable;
    }
    let window_s = sample.window_s.max(sample.active_s);
    let delta_rate =
        (u128::from(sample.delta_mcu.unsigned_abs()) * 3_600).div_ceil(u128::from(window_s));
    let delta_rate = MilliCu(i64::try_from(delta_rate).unwrap_or(i64::MAX));
    if above_plan(delta_rate) {
        return G11Verdict::Exceeded(delta_rate);
    }
    compute_g11_calibrated_rate(
        window_s,
        sample.live_rate_max_mcu_h,
        sample.delta_mcu,
        false,
        false,
    )
    .map_or(G11Verdict::NotMeasurable, G11Verdict::Proven)
}

/// Conservative burn estimate for one lease in the settlement window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseBurnEstimate {
    pub lease_id: String,
    pub estimated_burn: MilliCu,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseAttribution {
    pub lease_id: String,
    pub settled_mcu: MilliCu,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettlementAttribution {
    /// Same order as the input leases.
    pub leases: Vec<LeaseAttribution>,
    /// Estimated burn that the balance does not show yet. It stays held.
    pub unresolved_mcu: MilliCu,
    /// Account consumption above all estimates. No project pays it.
    pub unattributed_mcu: MilliCu,
}

/// Attribute an observed balance decrease to the leases of one settlement window.
///
/// * `0 < delta <= sum(estimates)`: split `delta` pro rata. The shares add to exactly `delta`.
/// * `delta > sum(estimates)`: each lease pays its estimate; the excess is unattributed.
/// * `delta == 0`: nothing settles and the estimates stay unresolved.
///
/// A negative `delta` is an error, so a deposit can never reduce recorded use.
pub fn attribute_monthly_settlement(
    leases: &[LeaseBurnEstimate],
    observed_delta_mcu: i64,
    total_active_duration_s: u64,
) -> Result<SettlementAttribution, DomainMathError> {
    if observed_delta_mcu < 0 {
        return Err(DomainMathError::BalanceIncreased { observed_delta_mcu });
    }
    if let Some(bad) = leases.iter().find(|l| l.estimated_burn.0 < 0) {
        return Err(DomainMathError::NegativeEstimate {
            lease_id: bad.lease_id.clone(),
        });
    }
    let sum = leases
        .iter()
        .try_fold(0_i128, |acc, l| {
            acc.checked_add(i128::from(l.estimated_burn.0))
        })
        .ok_or(DomainMathError::Overflow)?;
    let delta = i128::from(observed_delta_mcu);
    let to_mcu = |v: i128| {
        i64::try_from(v)
            .map(MilliCu)
            .map_err(|_| DomainMathError::Overflow)
    };

    let (shares, unresolved, unattributed): (Vec<i128>, i128, i128) = if delta == 0 {
        if total_active_duration_s == 0 && sum > 0 {
            return Err(DomainMathError::EstimateWithoutActiveDuration);
        }
        (vec![0; leases.len()], sum, 0)
    } else if delta <= sum {
        (pro_rata(leases, delta, sum)?, 0, 0)
    } else {
        let full = leases.iter().map(|l| i128::from(l.estimated_burn.0));
        (full.collect(), 0, delta - sum)
    };

    let mut attributed = Vec::with_capacity(leases.len());
    for (lease, share) in leases.iter().zip(shares) {
        attributed.push(LeaseAttribution {
            lease_id: lease.lease_id.clone(),
            settled_mcu: to_mcu(share)?,
        });
    }
    Ok(SettlementAttribution {
        leases: attributed,
        unresolved_mcu: to_mcu(unresolved)?,
        unattributed_mcu: to_mcu(unattributed)?,
    })
}

/// Largest-remainder split of `delta` over the estimates, for `0 < delta <= sum`.
///
/// Ties go to the lower `lease_id`, so the input order does not change any share. A share
/// never exceeds its estimate, and a zero estimate gets zero.
fn pro_rata(
    leases: &[LeaseBurnEstimate],
    delta: i128,
    sum: i128,
) -> Result<Vec<i128>, DomainMathError> {
    let mut shares = Vec::with_capacity(leases.len());
    let mut remainders = Vec::with_capacity(leases.len());
    for (index, lease) in leases.iter().enumerate() {
        let scaled = delta
            .checked_mul(i128::from(lease.estimated_burn.0))
            .ok_or(DomainMathError::Overflow)?;
        shares.push(scaled / sum);
        remainders.push((scaled % sum, lease.lease_id.as_str(), index));
    }
    remainders.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)).then(a.2.cmp(&b.2)));
    let mut left = delta - shares.iter().sum::<i128>();
    for (_, _, index) in remainders {
        if left == 0 {
            break;
        }
        shares[index] += 1;
        left -= 1;
    }
    Ok(shares)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn estimates(values: &[(&str, i64)]) -> Vec<LeaseBurnEstimate> {
        values
            .iter()
            .map(|&(id, mcu)| LeaseBurnEstimate {
                lease_id: id.to_string(),
                estimated_burn: MilliCu(mcu),
            })
            .collect()
    }

    fn shares(attribution: &SettlementAttribution) -> Vec<i64> {
        attribution.leases.iter().map(|l| l.settled_mcu.0).collect()
    }

    #[test]
    fn conversions_round_in_the_conservative_direction() {
        for (value, floor, ceil) in [
            (2.588, 2_588, 2_588),
            (2.5881, 2_588, 2_589),
            (123.4569, 123_456, 123_457),
            (1.001, 1_001, 1_001),
            (0.000_000_1, 0, 1),
            (0.1 + 0.2, 300, 301),
            (1_400.0, 1_400_000, 1_400_000),
            (0.0, 0, 0),
            (-0.0, 0, 0),
        ] {
            assert_eq!(floor_cu_to_mcu(value), Ok(MilliCu(floor)), "floor {value}");
            assert_eq!(ceil_rate_to_mcu_h(value), Ok(MilliCu(ceil)), "ceil {value}");
        }
    }

    #[test]
    fn every_three_decimal_value_converts_exactly() {
        for n in 0..=200_000_i64 {
            let value = n as f64 / 1_000.0;
            assert_eq!(floor_cu_to_mcu(value), Ok(MilliCu(n)), "floor {value}");
            assert_eq!(ceil_rate_to_mcu_h(value), Ok(MilliCu(n)), "ceil {value}");
        }
    }

    #[test]
    fn conversions_reject_non_finite_negative_and_overflow() {
        for (value, error) in [
            (f64::NAN, DomainMathError::NonFinite),
            (f64::INFINITY, DomainMathError::NonFinite),
            (f64::NEG_INFINITY, DomainMathError::NonFinite),
            (-0.001, DomainMathError::Negative),
            (1e16, DomainMathError::Overflow),
            (f64::MAX, DomainMathError::Overflow),
        ] {
            assert_eq!(floor_cu_to_mcu(value), Err(error.clone()), "floor {value}");
            assert_eq!(ceil_rate_to_mcu_h(value), Err(error), "ceil {value}");
        }
        assert!(floor_cu_to_mcu(9e15).is_ok());
    }

    #[test]
    fn g11_takes_the_higher_of_rate_and_delta_then_adds_15_percent() {
        // Delta rate 431 * 3600 / 600 = 2586 < observed 2588 -> ceil(2976.2) = 2977.
        assert_eq!(
            compute_g11_calibrated_rate(600, MilliCu(2_588), 431, false, false),
            Ok(MilliCu(2_977))
        );
        // Delta rate 500 * 3600 / 600 = 3000 > observed 2588 -> 3450.
        assert_eq!(
            compute_g11_calibrated_rate(600, MilliCu(2_588), 500, false, false),
            Ok(MilliCu(3_450))
        );
        // Both ceilings: ceil(1 * 3600 / 700) = 6 -> ceil(6.9) = 7.
        assert_eq!(
            compute_g11_calibrated_rate(700, MilliCu::ZERO, 1, false, false),
            Ok(MilliCu(7))
        );
        // A rate alone is enough.
        assert_eq!(
            compute_g11_calibrated_rate(600, MilliCu(100), 0, false, false),
            Ok(MilliCu(115))
        );
    }

    #[test]
    fn g11_rejects_unusable_samples() {
        let rate = MilliCu(2_588);
        assert!(matches!(
            compute_g11_calibrated_rate(599, rate, 431, false, false),
            Err(G11Error::TooShort { .. })
        ));
        assert_eq!(
            compute_g11_calibrated_rate(600, rate, 431, true, false),
            Err(G11Error::ExternalActivityDetected)
        );
        assert_eq!(
            compute_g11_calibrated_rate(600, rate, 431, false, true),
            Err(G11Error::BalanceAnomaly)
        );
        assert_eq!(
            compute_g11_calibrated_rate(600, rate, -1, false, false),
            Err(G11Error::BalanceAnomaly)
        );
        assert_eq!(
            compute_g11_calibrated_rate(600, MilliCu(-1), 431, false, false),
            Err(G11Error::NegativeRate)
        );
        assert_eq!(
            compute_g11_calibrated_rate(600, MilliCu::ZERO, 0, false, false),
            Err(G11Error::Inconclusive)
        );
        assert_eq!(
            compute_g11_calibrated_rate(600, MilliCu(i64::MAX), 0, false, false),
            Err(G11Error::Overflow)
        );
        assert_eq!(
            compute_g11_calibrated_rate(600, MilliCu::ZERO, i64::MAX, false, false),
            Err(G11Error::Overflow)
        );
    }

    #[test]
    fn g11_samples_need_600_s_of_run_time_and_a_balance_that_only_falls() {
        let good = G11Sample {
            active_s: 600,
            window_s: 600,
            delta_mcu: 431,
            live_rate_max_mcu_h: MilliCu(2_588),
            external_activity: false,
            balance_increased: false,
        };
        let verdict = |sample: G11Sample, plan| evaluate_g11_sample(&sample, plan);
        assert_eq!(verdict(good, None), G11Verdict::Proven(MilliCu(2_977)));
        let short = G11Sample {
            active_s: 599,
            window_s: 3_600,
            ..good
        };
        assert_eq!(verdict(short, None), G11Verdict::NotMeasurable);
        let rose = G11Sample {
            balance_increased: true,
            ..good
        };
        assert_eq!(verdict(rose, None), G11Verdict::Inconclusive);
        let shared = G11Sample {
            external_activity: true,
            ..good
        };
        assert_eq!(
            verdict(shared, Some(MilliCu(2_588))),
            G11Verdict::NotMeasurable
        );
        // The sample holds only unshared rates, so one above the plan is this runtime's own.
        assert_eq!(
            verdict(shared, Some(MilliCu(1))),
            G11Verdict::Exceeded(MilliCu(2_588))
        );

        // The plan is a maximum: equal passes, one more fails.
        let plan = Some(MilliCu(2_588));
        assert_eq!(verdict(good, plan), G11Verdict::Proven(MilliCu(2_977)));
        let fast = G11Sample {
            live_rate_max_mcu_h: MilliCu(2_589),
            active_s: 0,
            ..good
        };
        assert_eq!(verdict(fast, plan), G11Verdict::Exceeded(MilliCu(2_589)));
        // 432 mCU in 600 s is 2,592 mCU/h.
        let drained = G11Sample {
            delta_mcu: 432,
            ..good
        };
        assert_eq!(verdict(drained, plan), G11Verdict::Exceeded(MilliCu(2_592)));
    }

    #[test]
    fn settlement_splits_the_delta_pro_rata_without_loss() {
        let leases = estimates(&[("b", 100), ("a", 100), ("c", 100), ("zero", 0)]);
        let got = attribute_monthly_settlement(&leases, 101, 1_800).unwrap();
        // 101 / 3 leaves two extra mCU. Equal remainders go to the lower lease IDs.
        assert_eq!(shares(&got), vec![34, 34, 33, 0]);
        assert_eq!(got.unresolved_mcu, MilliCu::ZERO);
        assert_eq!(got.unattributed_mcu, MilliCu::ZERO);
    }

    #[test]
    fn settlement_pro_rata_sum_is_exact_and_order_independent() {
        let leases = estimates(&[("a", 1), ("b", 7), ("c", 11), ("d", 0), ("e", 13)]);
        let mut reversed = leases.clone();
        reversed.reverse();
        for delta in 1..=32 {
            let got = attribute_monthly_settlement(&leases, delta, 600).unwrap();
            assert_eq!(shares(&got).iter().sum::<i64>(), delta);
            for (share, lease) in got.leases.iter().zip(&leases) {
                assert!(share.settled_mcu <= lease.estimated_burn);
            }
            let mut other = attribute_monthly_settlement(&reversed, delta, 600).unwrap();
            other.leases.reverse();
            assert_eq!(got, other, "delta {delta}");
        }
    }

    #[test]
    fn settlement_books_the_excess_as_unattributed() {
        let leases = estimates(&[("a", 100), ("b", 50)]);
        let got = attribute_monthly_settlement(&leases, 400, 600).unwrap();
        assert_eq!(shares(&got), vec![100, 50]);
        assert_eq!(got.unattributed_mcu, MilliCu(250));
        assert_eq!(got.unresolved_mcu, MilliCu::ZERO);

        let idle = estimates(&[("a", 0)]);
        for leases in [idle.as_slice(), &[]] {
            let got = attribute_monthly_settlement(leases, 9, 0).unwrap();
            assert_eq!(got.unattributed_mcu, MilliCu(9));
        }
    }

    #[test]
    fn settlement_holds_the_estimate_while_the_balance_lags() {
        let leases = estimates(&[("a", 100), ("b", 50)]);
        let got = attribute_monthly_settlement(&leases, 0, 600).unwrap();
        assert_eq!(shares(&got), vec![0, 0]);
        assert_eq!(got.unresolved_mcu, MilliCu(150));
        assert_eq!(got.unattributed_mcu, MilliCu::ZERO);
    }

    #[test]
    fn settlement_rejects_deposits_and_inconsistent_input() {
        let leases = estimates(&[("a", 100)]);
        assert_eq!(
            attribute_monthly_settlement(&leases, -5, 600),
            Err(DomainMathError::BalanceIncreased {
                observed_delta_mcu: -5
            })
        );
        assert_eq!(
            attribute_monthly_settlement(&leases, 0, 0),
            Err(DomainMathError::EstimateWithoutActiveDuration)
        );
        assert_eq!(
            attribute_monthly_settlement(&estimates(&[("bad", -1)]), 0, 600),
            Err(DomainMathError::NegativeEstimate {
                lease_id: "bad".into()
            })
        );
        assert_eq!(
            attribute_monthly_settlement(&[], 0, 0)
                .unwrap()
                .unresolved_mcu,
            MilliCu::ZERO
        );
        let huge = estimates(&[("a", i64::MAX), ("b", i64::MAX)]);
        assert_eq!(
            attribute_monthly_settlement(&huge, 0, 600),
            Err(DomainMathError::Overflow)
        );
    }
}
