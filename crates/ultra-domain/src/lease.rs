use serde::{Deserialize, Serialize};
use crate::units::MilliCu;

/// Hardware execution lane inside Colab (max 1 GPU + max 1 TPU concurrently).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LaneKind {
    Gpu,
    Tpu,
}

impl LaneKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gpu => "GPU",
            Self::Tpu => "TPU",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "GPU" => Some(Self::Gpu),
            "TPU" => Some(Self::Tpu),
            _ => None,
        }
    }
}

/// Verified Revision 2.1 Colab accelerators and conservative surged planning rates (mCU/h).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Accelerator {
    G4Blackwell,
    A100_80G,
    L4Ada,
    TpuV6e1,
    TpuV5e1,
}

impl Accelerator {
    pub const ALL: [Accelerator; 5] = [
        Accelerator::G4Blackwell,
        Accelerator::A100_80G,
        Accelerator::L4Ada,
        Accelerator::TpuV6e1,
        Accelerator::TpuV5e1,
    ];

    pub const fn lane(self) -> LaneKind {
        match self {
            Self::G4Blackwell | Self::A100_80G | Self::L4Ada => LaneKind::Gpu,
            Self::TpuV6e1 | Self::TpuV5e1 => LaneKind::Tpu,
        }
    }

    /// Conservative surged planning rate in integer mCU/h (E05 / Table 3).
    pub const fn surged_rate_mcu_h(self) -> MilliCu {
        match self {
            Self::G4Blackwell => MilliCu(12_880),
            Self::A100_80G => MilliCu(15_157),
            Self::L4Ada => MilliCu(2_588),
            Self::TpuV6e1 => MilliCu(7_004),
            Self::TpuV5e1 => MilliCu(3_554),
        }
    }

    pub const fn vram_tenths_gb(self) -> u16 {
        match self {
            Self::G4Blackwell => 960,
            Self::A100_80G => 800,
            Self::L4Ada => 240,
            Self::TpuV6e1 => 285,
            Self::TpuV5e1 => 160,
        }
    }

    pub const fn short_name(self) -> &'static str {
        match self {
            Self::G4Blackwell => "G4",
            Self::A100_80G => "A100-80G",
            Self::L4Ada => "L4",
            Self::TpuV6e1 => "TPU v6e-1",
            Self::TpuV5e1 => "TPU v5e-1",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "G4" | "G4Blackwell" => Some(Self::G4Blackwell),
            "A100-80G" | "A100_80G" => Some(Self::A100_80G),
            "L4" | "L4Ada" => Some(Self::L4Ada),
            "TPU v6e-1" | "TpuV6e1" => Some(Self::TpuV6e1),
            "TPU v5e-1" | "TpuV5e1" => Some(Self::TpuV5e1),
            _ => None,
        }
    }
}

/// Explicit, monotone lease lifecycle state machine (P0-4).
///
/// ```text
/// RESERVED -> STARTING -> (ACTIVE | UNKNOWN)
///   ACTIVE  -> STOP_REQUESTED -> RELEASE_CONFIRMED -> SETTLING -> RELEASED
///   UNKNOWN -> (ACTIVE | STOP_REQUESTED | RELEASE_CONFIRMED) via reconciliation
/// ```
///
/// The 1,200-second settlement cooldown begins ONLY upon entering `RELEASE_CONFIRMED`/`SETTLING`,
/// never when the operator merely requests a stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LeaseState {
    Reserved,
    Starting,
    Active,
    Unknown,
    StopRequested,
    ReleaseConfirmed,
    Settling,
    Released,
}

impl LeaseState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reserved => "RESERVED",
            Self::Starting => "STARTING",
            Self::Active => "ACTIVE",
            Self::Unknown => "UNKNOWN",
            Self::StopRequested => "STOP_REQUESTED",
            Self::ReleaseConfirmed => "RELEASE_CONFIRMED",
            Self::Settling => "SETTLING",
            Self::Released => "RELEASED",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Reserved => "RESERVED",
            Self::Starting => "STARTING",
            Self::Active => "ACTIVE",
            Self::Unknown => "UNKNOWN",
            Self::StopRequested => "STOPPING",
            Self::ReleaseConfirmed => "REL_CONF",
            Self::Settling => "SETTLING",
            Self::Released => "RELEASED",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "RESERVED" => Some(Self::Reserved),
            "STARTING" => Some(Self::Starting),
            "ACTIVE" => Some(Self::Active),
            "UNKNOWN" => Some(Self::Unknown),
            "STOP_REQUESTED" => Some(Self::StopRequested),
            "RELEASE_CONFIRMED" => Some(Self::ReleaseConfirmed),
            "SETTLING" => Some(Self::Settling),
            "RELEASED" => Some(Self::Released),
            _ => None,
        }
    }

    /// True if this lease still holds its hardware lane and blocks new leases on the same lane.
    pub const fn occupies_lane(self) -> bool {
        !matches!(self, Self::Released)
    }

    /// True if this lease may still be burning Colab compute units.
    pub const fn potentially_burning(self) -> bool {
        matches!(
            self,
            Self::Reserved | Self::Starting | Self::Active | Self::Unknown | Self::StopRequested
        )
    }

    /// True if this lease holds reserved mCU in the balance equation until settlement completes.
    pub const fn holds_reservation(self) -> bool {
        !matches!(self, Self::Released)
    }

    /// True if this lease requires reconciliation before any new admission is permitted.
    pub const fn blocks_new_admission(self) -> bool {
        matches!(self, Self::Unknown | Self::StopRequested)
    }

    /// Explicit state transition guard (enforced in both Rust and SQLite triggers).
    pub const fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Reserved, Self::Starting)
                | (Self::Reserved, Self::StopRequested)
                | (Self::Reserved, Self::ReleaseConfirmed)
                | (Self::Starting, Self::Active)
                | (Self::Starting, Self::Unknown)
                | (Self::Starting, Self::StopRequested)
                | (Self::Starting, Self::ReleaseConfirmed)
                | (Self::Active, Self::Unknown)
                | (Self::Active, Self::StopRequested)
                | (Self::Active, Self::ReleaseConfirmed)
                | (Self::Unknown, Self::Active)
                | (Self::Unknown, Self::StopRequested)
                | (Self::Unknown, Self::ReleaseConfirmed)
                | (Self::StopRequested, Self::Unknown)
                | (Self::StopRequested, Self::ReleaseConfirmed)
                | (Self::ReleaseConfirmed, Self::Settling)
                | (Self::Settling, Self::Released)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_state_prevents_skipping_settlement() {
        assert!(!LeaseState::StopRequested.can_transition_to(LeaseState::Released));
        assert!(!LeaseState::StopRequested.can_transition_to(LeaseState::Settling));
        assert!(!LeaseState::Active.can_transition_to(LeaseState::Released));
        assert!(LeaseState::StopRequested.can_transition_to(LeaseState::ReleaseConfirmed));
        assert!(LeaseState::ReleaseConfirmed.can_transition_to(LeaseState::Settling));
        assert!(LeaseState::Settling.can_transition_to(LeaseState::Released));
    }

    #[test]
    fn released_is_terminal() {
        for next in [
            LeaseState::Reserved,
            LeaseState::Starting,
            LeaseState::Active,
            LeaseState::Unknown,
            LeaseState::StopRequested,
            LeaseState::ReleaseConfirmed,
            LeaseState::Settling,
            LeaseState::Released,
        ] {
            assert!(!LeaseState::Released.can_transition_to(next));
        }
    }
}
