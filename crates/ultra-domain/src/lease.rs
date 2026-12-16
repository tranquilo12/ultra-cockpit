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
///   RESERVED | STARTING -> VOIDED (terminal: the provider never created a runtime)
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
    /// Terminal state for a lease that never had a runtime. It skips the settlement cooldown.
    Voided,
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
            Self::Voided => "VOIDED",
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
            Self::Voided => "VOIDED",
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
            "VOIDED" => Some(Self::Voided),
            _ => None,
        }
    }

    /// True if no further transition is possible.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Released | Self::Voided)
    }

    /// True if this lease still holds its hardware lane and blocks new leases on the same lane.
    pub const fn occupies_lane(self) -> bool {
        !self.is_terminal()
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
        !self.is_terminal()
    }

    /// True if this lease requires reconciliation before any new admission is permitted.
    pub const fn blocks_new_admission(self) -> bool {
        matches!(self, Self::Unknown | Self::StopRequested)
    }

    /// Explicit state transition guard (enforced in both Rust and SQLite triggers).
    ///
    /// This is the shape of the graph only. It does not know whether a create request left the
    /// Mac, or whether a stop is latched. Callers that have that data must use
    /// [`can_transition_with_latch`] or [`can_transition_to_voided`].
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
                | (Self::Reserved, Self::Voided)
                | (Self::Starting, Self::Voided)
        )
    }
}

/// What the daemon does with an owned runtime when the Mac is about to sleep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SleepPolicy {
    #[default]
    StopOnSleep,
    KeepRunning,
}

/// Anti-bypass rule for `VOIDED`, which releases a lease without settlement.
///
/// It is permitted only from `RESERVED` or `STARTING`, and only when a runtime cannot exist:
/// the create request was never sent, or the provider refused it with proof that nothing was
/// created (a definite 4xx). An ambiguous or accepted create can never be voided.
pub const fn can_transition_to_voided(
    from: LeaseState,
    create_operation_sent: bool,
    proven_non_creating_refusal: bool,
) -> bool {
    from.can_transition_to(LeaseState::Voided)
        && (!create_operation_sent || proven_non_creating_refusal)
}

/// Transition guard with the permanent stop latch and the anti-bypass rule for `VOIDED`.
///
/// A recorded stop request is permanent: the lease can never move to `STARTING` or `ACTIVE`
/// again, so a sleep or restart cannot turn a stopped lease back into a running one.
///
/// This function knows of no provider refusal. For a refused create that was already sent,
/// use [`can_transition_to_voided`].
pub const fn can_transition_with_latch(
    from: LeaseState,
    to: LeaseState,
    stop_requested_wall_s: Option<i64>,
    create_operation_sent: bool,
) -> bool {
    match to {
        LeaseState::Voided => can_transition_to_voided(from, create_operation_sent, false),
        LeaseState::Starting | LeaseState::Active if stop_requested_wall_s.is_some() => false,
        _ => from.can_transition_to(to),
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

    const ALL: [LeaseState; 9] = [
        LeaseState::Reserved,
        LeaseState::Starting,
        LeaseState::Active,
        LeaseState::Unknown,
        LeaseState::StopRequested,
        LeaseState::ReleaseConfirmed,
        LeaseState::Settling,
        LeaseState::Released,
        LeaseState::Voided,
    ];

    #[test]
    fn state_names_round_trip() {
        for state in ALL {
            assert_eq!(LeaseState::parse(state.as_str()), Some(state));
        }
        assert_eq!(LeaseState::Voided.as_str(), "VOIDED");
        assert_eq!(LeaseState::Voided.short_label(), "VOIDED");
    }

    #[test]
    fn voided_is_terminal_and_holds_nothing() {
        let voided = LeaseState::Voided;
        assert!(voided.is_terminal());
        assert!(!voided.occupies_lane());
        assert!(!voided.potentially_burning());
        assert!(!voided.holds_reservation());
        assert!(!voided.blocks_new_admission());
        for state in ALL {
            let terminal = matches!(state, LeaseState::Released | LeaseState::Voided);
            assert_eq!(state.is_terminal(), terminal);
            assert_eq!(state.occupies_lane(), !terminal);
            assert_eq!(state.holds_reservation(), !terminal);
            assert!(!voided.can_transition_to(state));
            assert!(!LeaseState::Released.can_transition_to(state));
        }
    }

    #[test]
    fn voided_is_reachable_only_when_no_runtime_can_exist() {
        for from in ALL {
            let early = matches!(from, LeaseState::Reserved | LeaseState::Starting);
            assert_eq!(from.can_transition_to(LeaseState::Voided), early);
            for sent in [false, true] {
                for refused in [false, true] {
                    assert_eq!(
                        can_transition_to_voided(from, sent, refused),
                        early && (!sent || refused),
                        "{from:?} sent={sent} refused={refused}"
                    );
                }
                for latch in [None, Some(1_796_000_000)] {
                    assert_eq!(
                        can_transition_with_latch(from, LeaseState::Voided, latch, sent),
                        early && !sent,
                        "{from:?} sent={sent} latch={latch:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_stop_latch_is_permanent() {
        let latch = Some(1_796_000_000);
        assert!(can_transition_with_latch(
            LeaseState::Unknown,
            LeaseState::Active,
            None,
            true
        ));
        assert!(!can_transition_with_latch(
            LeaseState::Unknown,
            LeaseState::Active,
            latch,
            true
        ));
        for from in ALL {
            for to in ALL {
                if matches!(to, LeaseState::Voided) {
                    continue;
                }
                let running = matches!(to, LeaseState::Starting | LeaseState::Active);
                assert_eq!(
                    can_transition_with_latch(from, to, latch, true),
                    !running && from.can_transition_to(to),
                    "{from:?} -> {to:?}"
                );
                assert_eq!(
                    can_transition_with_latch(from, to, None, true),
                    from.can_transition_to(to)
                );
            }
        }
    }

    #[test]
    fn sleep_policy_defaults_to_stop() {
        assert_eq!(SleepPolicy::default(), SleepPolicy::StopOnSleep);
    }
}
