use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Exact integer milli-Compute Units (1.000 CU = 1_000 mCU).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MilliCu(pub i64);

/// Exact integer micro-USD (1.00 USD = 1_000_000 uUSD; $0.025 canary = 25_000 uUSD).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MicroUsd(pub i64);

/// Non-negative duration in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Seconds(pub u64);

/// Flow Video or Music credits (integer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FlowCredits(pub i64);

#[derive(Debug, Error, PartialEq, Eq)]
pub enum UnitError {
    #[error("negative value not permitted: {0}")]
    Negative(i64),
    #[error("integer overflow in checked arithmetic")]
    Overflow,
    #[error("value {0} exceeds SQLite signed i64 range")]
    OutOfI64Range(u128),
    #[error("zero duration is not permitted where positive ttl_s is required")]
    ZeroDuration,
}

impl MilliCu {
    pub const ZERO: Self = Self(0);
    pub const HARD_CLIFF: Self = Self(40_000);
    pub const SOFT_FLOOR: Self = Self(80_000);
    pub const MAX_COMBINED_RATE_PER_H: Self = Self(18_000);
    pub const MONTHLY_GRANT: Self = Self(1_000_000);

    pub fn from_cu_exact(cu: i64) -> Result<Self, UnitError> {
        if cu < 0 {
            return Err(UnitError::Negative(cu));
        }
        cu.checked_mul(1_000)
            .map(Self)
            .ok_or(UnitError::Overflow)
    }

    pub fn checked_add(self, rhs: Self) -> Result<Self, UnitError> {
        self.0
            .checked_add(rhs.0)
            .map(Self)
            .ok_or(UnitError::Overflow)
    }

    pub fn checked_sub(self, rhs: Self) -> Result<Self, UnitError> {
        self.0
            .checked_sub(rhs.0)
            .map(Self)
            .ok_or(UnitError::Overflow)
    }

    /// Format as fixed-precision decimal CU (e.g. `40.000`).
    pub fn format_cu(self) -> String {
        let sign = if self.0 < 0 { "-" } else { "" };
        let abs = self.0.unsigned_abs();
        format!("{sign}{}.{:03}", abs / 1_000, abs % 1_000)
    }

    /// Format compact CU with 1 decimal (e.g. `920.0`).
    pub fn format_cu_short(self) -> String {
        let sign = if self.0 < 0 { "-" } else { "" };
        let abs = self.0.unsigned_abs();
        format!("{sign}{}.{}", abs / 1_000, (abs % 1_000) / 100)
    }
}

impl MicroUsd {
    pub const ZERO: Self = Self(0);
    pub const MONTHLY_GRANT: Self = Self(40_000_000);
    pub const ACTIVE_CEILING: Self = Self(36_000_000);
    pub const HARD_BREAKER_RESERVE: Self = Self(4_000_000);
    pub const HOURLY_STOP_LIMIT: Self = Self(500_000);
    pub const CANARY_TOTAL: Self = Self(50_000);
    pub const CANARY_ROUTE: Self = Self(25_000);

    pub fn from_cents(cents: i64) -> Result<Self, UnitError> {
        if cents < 0 {
            return Err(UnitError::Negative(cents));
        }
        cents
            .checked_mul(10_000)
            .map(Self)
            .ok_or(UnitError::Overflow)
    }

    pub fn checked_add(self, rhs: Self) -> Result<Self, UnitError> {
        self.0
            .checked_add(rhs.0)
            .map(Self)
            .ok_or(UnitError::Overflow)
    }

    pub fn checked_sub(self, rhs: Self) -> Result<Self, UnitError> {
        self.0
            .checked_sub(rhs.0)
            .map(Self)
            .ok_or(UnitError::Overflow)
    }

    /// Format as dollars and cents (e.g. `$36.00`) or 3 decimals if sub-cent (e.g. `$0.025`).
    pub fn format_usd(self) -> String {
        let sign = if self.0 < 0 { "-" } else { "" };
        let abs = self.0.unsigned_abs();
        let dollars = abs / 1_000_000;
        let rem = abs % 1_000_000;
        if rem.is_multiple_of(10_000) {
            format!("{sign}${dollars}.{:02}", rem / 10_000)
        } else if rem.is_multiple_of(1_000) {
            format!("{sign}${dollars}.{:03}", rem / 1_000)
        } else {
            format!("{sign}${dollars}.{:06}", rem)
        }
    }
}

/// Exact integer ceiling reservation:
/// `reserved_mcu = ceil(rate_max_mcu_h * (ttl_s + tail_s) / 3600)`
///
/// Computed in `u128` as `(rate * total_s + 3599) / 3600` to avoid SQLite's
/// integer-division-before-ceil truncation bug (P0-1).
pub fn checked_reserved_mcu(
    rate_max_mcu_h: MilliCu,
    ttl_s: Seconds,
    tail_s: Seconds,
) -> Result<MilliCu, UnitError> {
    if rate_max_mcu_h.0 < 0 {
        return Err(UnitError::Negative(rate_max_mcu_h.0));
    }
    let total_s = (ttl_s.0 as u128)
        .checked_add(tail_s.0 as u128)
        .ok_or(UnitError::Overflow)?;
    let num = (rate_max_mcu_h.0 as u128)
        .checked_mul(total_s)
        .ok_or(UnitError::Overflow)?;
    let ceil_val = if num == 0 {
        0u128
    } else {
        num.checked_add(3_599).ok_or(UnitError::Overflow)? / 3_600
    };
    let as_i64 = i64::try_from(ceil_val).map_err(|_| UnitError::OutOfI64Range(ceil_val))?;
    Ok(MilliCu(as_i64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_integer_ceiling_matches_p0_1_repro() {
        // Astra 6.3 P0-1 repro: SQLite `ceil(12880 * (1 + 5400) / 3600)` erroneously yields 19323.
        // True ceiling is 19324.
        let got = checked_reserved_mcu(MilliCu(12_880), Seconds(1), Seconds(5_400)).unwrap();
        assert_eq!(got, MilliCu(19_324));
    }

    #[test]
    fn known_reservation_points() {
        // G4 1h pre-gate: 12880 * (3600 + 5400) / 3600 = 32200 exact
        assert_eq!(
            checked_reserved_mcu(MilliCu(12_880), Seconds(3_600), Seconds(5_400)).unwrap(),
            MilliCu(32_200)
        );
        // G4 1h post-gate: ceil(12880 * 4560 / 3600) = 16315
        assert_eq!(
            checked_reserved_mcu(MilliCu(12_880), Seconds(3_600), Seconds(960)).unwrap(),
            MilliCu(16_315)
        );
        // Max rate 18000 for 36 min (2160s) = 10800 exact
        assert_eq!(
            checked_reserved_mcu(MilliCu(18_000), Seconds(2_160), Seconds(0)).unwrap(),
            MilliCu(10_800)
        );
        // Max rate 18000 for 16 min (960s) = 4800 exact
        assert_eq!(
            checked_reserved_mcu(MilliCu(18_000), Seconds(0), Seconds(960)).unwrap(),
            MilliCu(4_800)
        );
    }

    #[test]
    fn microdollar_subcent_canary_precision() {
        assert_eq!(MicroUsd::CANARY_ROUTE.format_usd(), "$0.025");
        assert_eq!(MicroUsd::CANARY_TOTAL.format_usd(), "$0.05");
        assert_eq!(MicroUsd::ACTIVE_CEILING.format_usd(), "$36.00");
        assert_eq!(
            MicroUsd::CANARY_ROUTE.checked_add(MicroUsd::CANARY_ROUTE).unwrap(),
            MicroUsd::CANARY_TOTAL
        );
    }
}
