use serde::{Deserialize, Serialize};

/// Quantized checkpoint acceptance receipt (`bench_receipts.verdict`, E12 / E14).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchReceipt {
    pub receipt_id: String,
    pub model_rev: String,
    pub experiment: String,
    pub kl_divergence: f64,
    pub ppl_delta_pct: f64,
    pub delta_nll: f64,
    pub tier4_passed: u32,
    pub tier4_total: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BenchVerdict {
    Pass,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VerdictFailure {
    NonFiniteMetric,
    KlExceeded,
    PplDeltaExceeded,
    DeltaNllExceeded,
    Tier4Incomplete { passed: u32, total: u32 },
}

pub const MAX_KL: f64 = 0.0025;
pub const MAX_PPL_DELTA_PCT: f64 = 0.50;
pub const MAX_DELTA_NLL: f64 = 0.05;
pub const REQUIRED_TIER4: u32 = 22;

impl BenchReceipt {
    pub fn evaluate(&self) -> (BenchVerdict, Vec<VerdictFailure>) {
        let mut failures = Vec::new();
        if !self.kl_divergence.is_finite()
            || !self.ppl_delta_pct.is_finite()
            || !self.delta_nll.is_finite()
        {
            failures.push(VerdictFailure::NonFiniteMetric);
            return (BenchVerdict::Fail, failures);
        }
        if self.kl_divergence > MAX_KL || self.kl_divergence < 0.0 {
            failures.push(VerdictFailure::KlExceeded);
        }
        if self.ppl_delta_pct > MAX_PPL_DELTA_PCT {
            failures.push(VerdictFailure::PplDeltaExceeded);
        }
        if self.delta_nll > MAX_DELTA_NLL {
            failures.push(VerdictFailure::DeltaNllExceeded);
        }
        if self.tier4_total != REQUIRED_TIER4 || self.tier4_passed != REQUIRED_TIER4 {
            failures.push(VerdictFailure::Tier4Incomplete {
                passed: self.tier4_passed,
                total: self.tier4_total,
            });
        }
        if failures.is_empty() {
            (BenchVerdict::Pass, failures)
        } else {
            (BenchVerdict::Fail, failures)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp12_nvfp4_layers_20_23_fails_verdict() {
        let exp12 = BenchReceipt {
            receipt_id: "exp-12".into(),
            model_rev: "c9d02830".into(),
            experiment: "NVFP4 L20-23".into(),
            kl_divergence: 0.0021,
            ppl_delta_pct: 0.532,
            delta_nll: 0.03,
            tier4_passed: 21,
            tier4_total: 22,
        };
        let (verdict, reasons) = exp12.evaluate();
        assert_eq!(verdict, BenchVerdict::Fail);
        assert!(reasons.contains(&VerdictFailure::PplDeltaExceeded));
        assert!(reasons.contains(&VerdictFailure::Tier4Incomplete {
            passed: 21,
            total: 22
        }));
    }

    #[test]
    fn turbo_v3_passes_verdict() {
        let ok = BenchReceipt {
            receipt_id: "exp-08".into(),
            model_rev: "fcc1d88".into(),
            experiment: "Turbo v3 MXFP8 L20-23".into(),
            kl_divergence: 0.0011,
            ppl_delta_pct: 0.14,
            delta_nll: 0.01,
            tier4_passed: 22,
            tier4_total: 22,
        };
        assert_eq!(ok.evaluate(), (BenchVerdict::Pass, vec![]));
    }
}
