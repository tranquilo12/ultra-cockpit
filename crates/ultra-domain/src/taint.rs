use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Sensitivity rank: strictly monotone upward (1 < 2 < 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum DataTier {
    /// Public HF docs, Apache-2.0 weights, clean seeds.
    T2Public = 1,
    /// Private repos, bench receipts, D1–D8 evaluation pairs.
    T1Workspace = 2,
    /// Sovereign data: D9 minors, CBRN, raw OAuth/SSH keys — never leaves local Mac.
    T0Sovereign = 3,
}

impl DataTier {
    pub const ALL: [DataTier; 3] = [
        DataTier::T2Public,
        DataTier::T1Workspace,
        DataTier::T0Sovereign,
    ];

    pub fn from_rank(rank: i64) -> Result<Self, TaintError> {
        match rank {
            1 => Ok(Self::T2Public),
            2 => Ok(Self::T1Workspace),
            3 => Ok(Self::T0Sovereign),
            other => Err(TaintError::UnknownTier(other)),
        }
    }

    pub fn rank(self) -> i64 {
        self as u8 as i64
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::T2Public => "T2_PUBLIC",
            Self::T1Workspace => "T1_WORKSPACE",
            Self::T0Sovereign => "T0_SOVEREIGN",
        }
    }
}

/// Bitwise provenance mask (bits 0..=4 only; unknown bits rejected).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Provenance(u8);

impl Provenance {
    pub const NONE: Self = Self(0);
    pub const INKLING: Self = Self(1 << 0);            // 1
    pub const GOOGLE_AI: Self = Self(1 << 1);          // 2
    pub const GEMMA: Self = Self(1 << 2);              // 4
    pub const D9: Self = Self(1 << 3);                 // 8
    pub const AUP_SENSITIVE_EVAL: Self = Self(1 << 4); // 16
    pub const VALID_MASK: u8 = 0b0001_1111;            // 31

    pub fn from_bits(bits: i64) -> Result<Self, TaintError> {
        if bits < 0 || bits > i64::from(Self::VALID_MASK) {
            return Err(TaintError::UnknownProvenanceBits(bits));
        }
        Ok(Self(bits as u8))
    }

    pub const fn bits(self) -> u8 {
        self.0
    }

    pub const fn bits_i64(self) -> i64 {
        self.0 as i64
    }

    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn is_superset_of(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

/// Complete two-axis classification label (3 tiers × 32 provenance masks = 96 raw states).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TaintLabel {
    pub tier: DataTier,
    pub provenance: Provenance,
}

impl TaintLabel {
    pub const fn new(tier: DataTier, provenance: Provenance) -> Self {
        Self { tier, provenance }
    }

    /// Monotone join of two labels: max(tier), bitwise_or(provenance).
    /// Also enforces the semantic invariant that D9 provenance forces at least T0Sovereign.
    pub fn join(self, other: Self) -> Self {
        let prov = self.provenance.union(other.provenance);
        let mut tier = if self.tier >= other.tier {
            self.tier
        } else {
            other.tier
        };
        if prov.contains(Provenance::D9) {
            tier = DataTier::T0Sovereign;
        }
        Self {
            tier,
            provenance: prov,
        }
    }

    /// Check whether `self` (child/updated) validly dominates `parent` without laundering.
    pub fn dominates(self, parent: Self) -> bool {
        self.tier >= parent.tier && self.provenance.is_superset_of(parent.provenance)
    }

    /// Validate that an artifact classification is internally consistent (e.g. D9 must be T0).
    pub fn validate(self) -> Result<(), TaintError> {
        if self.provenance.contains(Provenance::D9) && self.tier != DataTier::T0Sovereign {
            return Err(TaintError::D9MustBeSovereign);
        }
        Ok(())
    }

    /// Check whether this label may flow to a destination execution sink.
    pub fn check_sink(self, sink: Sink) -> Result<(), TaintError> {
        self.validate()?;
        match sink {
            Sink::LocalM3Max => Ok(()),
            Sink::ZoneAEncryptedBackup => Ok(()),
            Sink::ColabZeroPort | Sink::GcpBatch => {
                if self.tier == DataTier::T0Sovereign {
                    return Err(TaintError::SovereignExportBlocked { sink });
                }
                if self.provenance.contains(Provenance::D9) {
                    return Err(TaintError::D9ExportBlocked { sink });
                }
                if sink == Sink::GcpBatch && self.provenance.contains(Provenance::AUP_SENSITIVE_EVAL)
                {
                    return Err(TaintError::AupEvalBlockedOnGcpBatch);
                }
                Ok(())
            }
            Sink::OpenWeightsInkling => {
                if self.provenance.contains(Provenance::GOOGLE_AI)
                    || self.provenance.contains(Provenance::GEMMA)
                {
                    return Err(TaintError::GoogleOrGemmaLaunderingBlocked);
                }
                if self.provenance.contains(Provenance::D9) {
                    return Err(TaintError::D9ExportBlocked { sink });
                }
                Ok(())
            }
            Sink::TpuTelemetryOnly => {
                if self.tier == DataTier::T0Sovereign
                    || self.provenance.contains(Provenance::D9)
                    || self.provenance.contains(Provenance::AUP_SENSITIVE_EVAL)
                {
                    return Err(TaintError::SovereignExportBlocked { sink });
                }
                Ok(())
            }
        }
    }

    /// Validate an in-place transition (art_no_launder) and disallow parent downgrade.
    pub fn validate_transition(from: Self, to: Self) -> Result<(), TaintError> {
        from.validate()?;
        to.validate()?;
        if !to.dominates(from) {
            return Err(TaintError::LaunderingRejected { from, to });
        }
        Ok(())
    }

    /// Validate lineage edge parent -> child (al_monotone).
    pub fn validate_lineage(parent: Self, child: Self) -> Result<(), TaintError> {
        parent.validate()?;
        child.validate()?;
        if !child.dominates(parent) {
            return Err(TaintError::LineageLaunderingRejected { parent, child });
        }
        Ok(())
    }

    /// Enumerate all 96 raw states (3 tiers × 32 provenance bitmasks).
    pub fn all_raw_states() -> Vec<Self> {
        let mut out = Vec::with_capacity(96);
        for tier in DataTier::ALL {
            for bits in 0..=Provenance::VALID_MASK {
                out.push(Self::new(tier, Provenance(bits)));
            }
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Sink {
    /// Local Mac M3 Max (:18128) — accepts all tiers including T0/D9/CBRN.
    LocalM3Max,
    /// Ephemeral Zero-Port Colab G4 / A100 / L4 (accepts T1/T2, blocks T0/D9).
    ColabZeroPort,
    /// Ephemeral Zero-Port TPU v6e-1 telemetry-only (`emit_text=false`).
    TpuTelemetryOnly,
    /// 6 isolated GCP Batch projects (accepts T1/T2, blocks T0/D9/AUP_SENSITIVE_EVAL).
    GcpBatch,
    /// Open-weight Inkling-2-Mini training/distillation (blocks GOOGLE_AI and GEMMA).
    OpenWeightsInkling,
    /// Client-side AES-256 encrypted `restic` Zone A archive on Google One.
    ZoneAEncryptedBackup,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TaintError {
    #[error("unknown DataTier rank: {0}")]
    UnknownTier(i64),
    #[error("unknown Provenance bitmask: {0} (allowed 0..=31)")]
    UnknownProvenanceBits(i64),
    #[error("D9 provenance requires DataTier::T0Sovereign")]
    D9MustBeSovereign,
    #[error("taint laundering rejected: cannot transition from {from:?} to {to:?}")]
    LaunderingRejected { from: TaintLabel, to: TaintLabel },
    #[error("lineage laundering rejected: child {child:?} does not dominate parent {parent:?}")]
    LineageLaunderingRejected {
        parent: TaintLabel,
        child: TaintLabel,
    },
    #[error("sovereign (T0) artifact cannot leave local Mac to sink {sink:?}")]
    SovereignExportBlocked { sink: Sink },
    #[error("D9 artifact cannot export to sink {sink:?}")]
    D9ExportBlocked { sink: Sink },
    #[error("AUP_SENSITIVE_EVAL artifact blocked on GCP Batch (route to G4 clean-room or local M3)")]
    AupEvalBlockedOnGcpBatch,
    #[error("GOOGLE_AI or GEMMA tainted output cannot enter OpenWeightsInkling training")]
    GoogleOrGemmaLaunderingBlocked,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhaustive_9216_raw_state_pairs() {
        let states = TaintLabel::all_raw_states();
        assert_eq!(states.len(), 96);
        let mut checked = 0usize;
        let mut allowed = 0usize;
        for &from in &states {
            for &to in &states {
                checked += 1;
                let res = TaintLabel::validate_transition(from, to);
                let expected_ok = from.validate().is_ok()
                    && to.validate().is_ok()
                    && to.tier >= from.tier
                    && to.provenance.is_superset_of(from.provenance);
                assert_eq!(res.is_ok(), expected_ok, "mismatch for {from:?} -> {to:?}");
                if res.is_ok() {
                    allowed += 1;
                }
            }
        }
        assert_eq!(checked, 9_216);
        assert!(allowed > 0 && allowed < checked);
    }

    #[test]
    fn google_and_gemma_blocked_from_inkling_open_weights() {
        let g = TaintLabel::new(DataTier::T2Public, Provenance::GOOGLE_AI);
        assert_eq!(
            g.check_sink(Sink::OpenWeightsInkling),
            Err(TaintError::GoogleOrGemmaLaunderingBlocked)
        );
        let gemma = TaintLabel::new(DataTier::T1Workspace, Provenance::GEMMA);
        assert_eq!(
            gemma.check_sink(Sink::OpenWeightsInkling),
            Err(TaintError::GoogleOrGemmaLaunderingBlocked)
        );
        let clean = TaintLabel::new(DataTier::T1Workspace, Provenance::INKLING);
        assert!(clean.check_sink(Sink::OpenWeightsInkling).is_ok());
    }

    #[test]
    fn d9_and_t0_locked_to_local_mac() {
        let d9 = TaintLabel::new(DataTier::T0Sovereign, Provenance::D9);
        assert!(d9.check_sink(Sink::LocalM3Max).is_ok());
        assert!(d9.check_sink(Sink::ColabZeroPort).is_err());
        assert!(d9.check_sink(Sink::GcpBatch).is_err());
        assert!(d9.check_sink(Sink::TpuTelemetryOnly).is_err());
        assert!(d9.check_sink(Sink::OpenWeightsInkling).is_err());

        // D9 on non-T0 tier is rejected on validation
        let bad = TaintLabel::new(DataTier::T1Workspace, Provenance::D9);
        assert_eq!(bad.validate(), Err(TaintError::D9MustBeSovereign));
    }

    #[test]
    fn unknown_bits_and_tiers_rejected() {
        assert!(DataTier::from_rank(0).is_err());
        assert!(DataTier::from_rank(4).is_err());
        assert!(Provenance::from_bits(-1).is_err());
        assert!(Provenance::from_bits(32).is_err());
    }
}
