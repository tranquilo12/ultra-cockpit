//! Dynamic hardware catalogue. A key is the exact provider text, so hardware that this build
//! does not know stays visible without becoming allocatable.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::lease::{Accelerator, LaneKind};
use crate::units::MilliCu;

const GPU_VARIANT: &str = "VARIANT_GPU";
const TPU_VARIANT: &str = "VARIANT_TPU";
const STANDARD_SHAPE: &str = "SHAPE_STANDARD";

/// Provider runtime specification, for example `VARIANT_GPU/L4/SHAPE_STANDARD`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HardwareSpecKey {
    pub variant: String,
    pub accelerator: String,
    pub shape: String,
}

impl HardwareSpecKey {
    pub fn canonical_key(&self) -> String {
        format!("{}/{}/{}", self.variant, self.accelerator, self.shape)
    }

    /// Parse exactly three non-empty segments. The text is not normalized.
    pub fn parse_canonical(s: &str) -> Option<Self> {
        let mut parts = s.split('/');
        let (variant, accelerator, shape) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some()
            || variant.is_empty()
            || accelerator.is_empty()
            || shape.is_empty()
        {
            return None;
        }
        Some(Self {
            variant: variant.to_string(),
            accelerator: accelerator.to_string(),
            shape: shape.to_string(),
        })
    }

    /// Key of a known accelerator. Only the standard shape has a planning rate.
    ///
    /// The provider offers `A100` in two shapes and names no VRAM size. `A100_80G` maps to the
    /// standard shape; the high-memory shape stays unknown until it has its own calibration.
    pub fn from_accelerator(accelerator: Accelerator) -> Self {
        let (variant, model) = match accelerator {
            Accelerator::G4Blackwell => (GPU_VARIANT, "G4"),
            Accelerator::A100_80G => (GPU_VARIANT, "A100"),
            Accelerator::L4Ada => (GPU_VARIANT, "L4"),
            Accelerator::TpuV6e1 => (TPU_VARIANT, "V6E1"),
            Accelerator::TpuV5e1 => (TPU_VARIANT, "V5E1"),
        };
        Self {
            variant: variant.to_string(),
            accelerator: model.to_string(),
            shape: STANDARD_SHAPE.to_string(),
        }
    }

    pub fn to_accelerator(&self) -> Option<Accelerator> {
        Accelerator::ALL
            .into_iter()
            .find(|&known| Self::from_accelerator(known) == *self)
    }

    /// Lane from the provider variant. CPU and unknown variants have no lane.
    pub fn infer_lane(&self) -> Option<LaneKind> {
        match self.variant.as_str() {
            GPU_VARIANT => Some(LaneKind::Gpu),
            TPU_VARIANT => Some(LaneKind::Tpu),
            _ => None,
        }
    }
}

/// One row of the hardware catalogue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareCatalogEntry {
    pub spec_key: HardwareSpecKey,
    pub lane: Option<LaneKind>,
    /// The provider lists the specification as eligible. This does not confirm capacity.
    pub eligible: bool,
    /// Cockpit may reserve this specification for production work.
    pub allocatable: bool,
    pub calibrated_rate_mcu_h: Option<MilliCu>,
    pub observed_vram_mb: Option<u64>,
    pub rate_observed_wall_s: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error, Serialize, Deserialize)]
pub enum CatalogError {
    #[error("lane does not match the provider variant")]
    LaneMismatch,
    #[error("calibrated rate is not positive")]
    NonPositiveRate,
    #[error("calibrated rate has no observation time")]
    MissingRateObservation,
    #[error("allocatable entry is not eligible")]
    AllocatableNotEligible,
    #[error("allocatable entry has no GPU or TPU lane")]
    AllocatableWithoutLane,
    #[error("allocatable entry has no calibrated rate")]
    AllocatableUncalibrated,
}

impl HardwareCatalogEntry {
    /// Build an entry and derive `lane` and `allocatable`.
    ///
    /// `calibration` is the calibrated rate with its observation time. A non-positive rate
    /// is dropped, so the entry stays visible as uncalibrated.
    pub fn new(
        spec_key: HardwareSpecKey,
        eligible: bool,
        calibration: Option<(MilliCu, i64)>,
        observed_vram_mb: Option<u64>,
    ) -> Self {
        let calibration = calibration.filter(|(rate, _)| rate.0 > 0);
        let lane = spec_key.infer_lane();
        Self {
            allocatable: eligible && lane.is_some() && calibration.is_some(),
            spec_key,
            lane,
            eligible,
            calibrated_rate_mcu_h: calibration.map(|(rate, _)| rate),
            observed_vram_mb,
            rate_observed_wall_s: calibration.map(|(_, wall_s)| wall_s),
        }
    }

    /// Check an entry that came from storage or a client.
    pub fn validate(&self) -> Result<(), CatalogError> {
        if self.lane != self.spec_key.infer_lane() {
            return Err(CatalogError::LaneMismatch);
        }
        if let Some(rate) = self.calibrated_rate_mcu_h {
            if rate.0 <= 0 {
                return Err(CatalogError::NonPositiveRate);
            }
            if self.rate_observed_wall_s.is_none() {
                return Err(CatalogError::MissingRateObservation);
            }
        }
        if self.allocatable {
            if !self.eligible {
                return Err(CatalogError::AllocatableNotEligible);
            }
            if self.lane.is_none() {
                return Err(CatalogError::AllocatableWithoutLane);
            }
            if self.calibrated_rate_mcu_h.is_none() {
                return Err(CatalogError::AllocatableUncalibrated);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(s: &str) -> HardwareSpecKey {
        HardwareSpecKey::parse_canonical(s).unwrap()
    }

    #[test]
    fn known_accelerators_round_trip_through_the_canonical_key() {
        assert_eq!(
            HardwareSpecKey::from_accelerator(Accelerator::L4Ada).canonical_key(),
            "VARIANT_GPU/L4/SHAPE_STANDARD"
        );
        for known in Accelerator::ALL {
            let spec = HardwareSpecKey::from_accelerator(known);
            assert_eq!(key(&spec.canonical_key()), spec);
            assert_eq!(spec.to_accelerator(), Some(known));
            assert_eq!(spec.infer_lane(), Some(known.lane()));
        }
    }

    #[test]
    fn unknown_hardware_stays_representable_without_a_known_accelerator() {
        for text in [
            "VARIANT_GPU/A100/SHAPE_HIGHMEM",
            "VARIANT_GPU/H100/SHAPE_STANDARD",
            "VARIANT_TPU/v6e1/SHAPE_STANDARD",
            "VARIANT_CPU/NONE/SHAPE_STANDARD",
        ] {
            let spec = key(text);
            assert_eq!(spec.canonical_key(), text);
            assert_eq!(spec.to_accelerator(), None, "{text}");
        }
    }

    #[test]
    fn lane_comes_only_from_the_gpu_and_tpu_variants() {
        assert_eq!(key("VARIANT_GPU/X/Y").infer_lane(), Some(LaneKind::Gpu));
        assert_eq!(key("VARIANT_TPU/X/Y").infer_lane(), Some(LaneKind::Tpu));
        assert_eq!(key("VARIANT_CPU/X/Y").infer_lane(), None);
        assert_eq!(key("GPU/X/Y").infer_lane(), None);
    }

    #[test]
    fn malformed_keys_do_not_parse() {
        for text in ["", "A", "A/B", "A/B/C/D", "/B/C", "A//C", "A/B/"] {
            assert_eq!(HardwareSpecKey::parse_canonical(text), None, "{text:?}");
        }
    }

    #[test]
    fn cpu_and_uncalibrated_entries_are_visible_but_not_allocatable() {
        let calibrated = Some((MilliCu(2_977), 1_796_000_000));
        let l4 = key("VARIANT_GPU/L4/SHAPE_STANDARD");
        let cpu = key("VARIANT_CPU/NONE/SHAPE_STANDARD");
        for entry in [
            HardwareCatalogEntry::new(cpu, true, calibrated, None),
            HardwareCatalogEntry::new(l4.clone(), true, None, None),
            HardwareCatalogEntry::new(l4.clone(), true, Some((MilliCu::ZERO, 1)), None),
            HardwareCatalogEntry::new(l4.clone(), false, calibrated, None),
        ] {
            assert!(!entry.allocatable);
            assert_eq!(entry.validate(), Ok(()));
        }
        let good = HardwareCatalogEntry::new(l4, true, calibrated, Some(23_034));
        assert!(good.allocatable);
        assert_eq!(good.validate(), Ok(()));
    }

    #[test]
    fn validate_rejects_inconsistent_rows() {
        let good = HardwareCatalogEntry::new(
            key("VARIANT_GPU/L4/SHAPE_STANDARD"),
            true,
            Some((MilliCu(2_977), 1_796_000_000)),
            None,
        );
        let check = |mutate: fn(&mut HardwareCatalogEntry), expected: CatalogError| {
            let mut entry = good.clone();
            mutate(&mut entry);
            assert_eq!(entry.validate(), Err(expected));
        };
        check(|e| e.lane = Some(LaneKind::Tpu), CatalogError::LaneMismatch);
        check(
            |e| e.calibrated_rate_mcu_h = Some(MilliCu::ZERO),
            CatalogError::NonPositiveRate,
        );
        check(
            |e| e.rate_observed_wall_s = None,
            CatalogError::MissingRateObservation,
        );
        check(|e| e.eligible = false, CatalogError::AllocatableNotEligible);
        check(
            |e| e.calibrated_rate_mcu_h = None,
            CatalogError::AllocatableUncalibrated,
        );
        check(
            |e| {
                e.spec_key.variant = "VARIANT_CPU".into();
                e.lane = None;
            },
            CatalogError::AllocatableWithoutLane,
        );
    }
}
