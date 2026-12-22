use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::units::{FlowCredits, MicroUsd, MilliCu};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerBudget {
    pub owner_id: String,
    pub colab_mcu: MilliCu,
    pub gcp_uusd: MicroUsd,
    pub flow_video: FlowCredits,
    pub flow_music: FlowCredits,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UltraPlanSpec {
    pub plan_name: String,
    pub monthly_price_usd_cents: u32,
    pub monthly_price_aed_fils: u32,
    pub colab_grant_mcu: MilliCu,
    pub colab_early_active_mcu: MilliCu,
    pub colab_active_ceiling_mcu: MilliCu,
    pub colab_hard_cliff_mcu: MilliCu,
    pub gcp_grant_uusd: MicroUsd,
    pub gcp_active_ceiling_uusd: MicroUsd,
    pub gcp_breaker_reserve_uusd: MicroUsd,
    pub flow_video_grant: FlowCredits,
    pub flow_video_active_ceiling: FlowCredits,
    pub flow_video_reserve: FlowCredits,
    pub flow_video_daily_bonus: FlowCredits,
    pub flow_music_grant: FlowCredits,
    pub flow_music_active_ceiling: FlowCredits,
    pub flow_music_reserve: FlowCredits,
    pub owners: Vec<OwnerBudget>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConservationError {
    #[error("Colab active sum {sum} != ceiling {ceiling} or +reserve {reserve} != grant {grant}")]
    ColabMismatch {
        sum: i64,
        ceiling: i64,
        reserve: i64,
        grant: i64,
    },
    #[error("GCP active sum {sum} != ceiling {ceiling} or +reserve {reserve} != grant {grant}")]
    GcpMismatch {
        sum: i64,
        ceiling: i64,
        reserve: i64,
        grant: i64,
    },
    #[error("Flow Video active sum {sum} != ceiling {ceiling} or +reserve {reserve} != grant {grant}")]
    FlowVideoMismatch {
        sum: i64,
        ceiling: i64,
        reserve: i64,
        grant: i64,
    },
    #[error("Flow Music active sum {sum} != ceiling {ceiling} or +reserve {reserve} != grant {grant}")]
    FlowMusicMismatch {
        sum: i64,
        ceiling: i64,
        reserve: i64,
        grant: i64,
    },
}

impl UltraPlanSpec {
    pub fn verify_conservation(&self) -> Result<(), ConservationError> {
        let sum_cu: i64 = self.owners.iter().map(|o| o.colab_mcu.0).sum();
        if sum_cu != self.colab_active_ceiling_mcu.0
            || sum_cu + self.colab_hard_cliff_mcu.0 != self.colab_grant_mcu.0
        {
            return Err(ConservationError::ColabMismatch {
                sum: sum_cu,
                ceiling: self.colab_active_ceiling_mcu.0,
                reserve: self.colab_hard_cliff_mcu.0,
                grant: self.colab_grant_mcu.0,
            });
        }

        let sum_gcp: i64 = self.owners.iter().map(|o| o.gcp_uusd.0).sum();
        if sum_gcp != self.gcp_active_ceiling_uusd.0
            || sum_gcp + self.gcp_breaker_reserve_uusd.0 != self.gcp_grant_uusd.0
        {
            return Err(ConservationError::GcpMismatch {
                sum: sum_gcp,
                ceiling: self.gcp_active_ceiling_uusd.0,
                reserve: self.gcp_breaker_reserve_uusd.0,
                grant: self.gcp_grant_uusd.0,
            });
        }

        let sum_fv: i64 = self.owners.iter().map(|o| o.flow_video.0).sum();
        if sum_fv != self.flow_video_active_ceiling.0
            || sum_fv + self.flow_video_reserve.0 != self.flow_video_grant.0
        {
            return Err(ConservationError::FlowVideoMismatch {
                sum: sum_fv,
                ceiling: self.flow_video_active_ceiling.0,
                reserve: self.flow_video_reserve.0,
                grant: self.flow_video_grant.0,
            });
        }

        let sum_fm: i64 = self.owners.iter().map(|o| o.flow_music.0).sum();
        if sum_fm != self.flow_music_active_ceiling.0
            || sum_fm + self.flow_music_reserve.0 != self.flow_music_grant.0
        {
            return Err(ConservationError::FlowMusicMismatch {
                sum: sum_fm,
                ceiling: self.flow_music_active_ceiling.0,
                reserve: self.flow_music_reserve.0,
                grant: self.flow_music_grant.0,
            });
        }

        Ok(())
    }
}

/// Verified Revision 2.1 monthly budget across all 12 repository owners + `ultra-cockpit` shared infra.
pub fn verified_rev21_plan() -> UltraPlanSpec {
    let row = |id: &str, cu: i64, cents: i64, fv: i64, fm: i64| OwnerBudget {
        owner_id: id.to_string(),
        colab_mcu: MilliCu(cu * 1_000),
        gcp_uusd: MicroUsd(cents * 10_000),
        flow_video: FlowCredits(fv),
        flow_music: FlowCredits(fm),
    };
    UltraPlanSpec {
        plan_name: "Google AI Ultra 5x (Rev 2.1)".to_string(),
        monthly_price_usd_cents: 9_999,
        monthly_price_aed_fils: 36_999,
        colab_grant_mcu: MilliCu::MONTHLY_GRANT,
        colab_early_active_mcu: MilliCu(920_000),
        colab_active_ceiling_mcu: MilliCu(960_000),
        colab_hard_cliff_mcu: MilliCu::HARD_CLIFF,
        gcp_grant_uusd: MicroUsd::MONTHLY_GRANT,
        gcp_active_ceiling_uusd: MicroUsd::ACTIVE_CEILING,
        gcp_breaker_reserve_uusd: MicroUsd::HARD_BREAKER_RESERVE,
        flow_video_grant: FlowCredits(10_000),
        flow_video_active_ceiling: FlowCredits(9_500),
        flow_video_reserve: FlowCredits(500),
        flow_video_daily_bonus: FlowCredits(50),
        flow_music_grant: FlowCredits(30_000),
        flow_music_active_ceiling: FlowCredits(29_000),
        flow_music_reserve: FlowCredits(1_000),
        owners: vec![
            row("TPSExperiments", 460, 0, 0, 0),
            row("abliteration-studio", 320, 0, 0, 0),
            row("MoneyMatters", 0, 0, 0, 0),
            row("clean-system", 0, 0, 0, 0),
            row("mag-collector", 0, 600, 500, 22_000),
            row("interior-architect", 90, 500, 7_500, 3_000),
            row("t3code-voice", 40, 550, 1_000, 3_000),
            row("KeepApplying", 0, 500, 0, 0),
            row("ProgramReAcredication", 0, 400, 0, 0),
            row("spice-pdf", 0, 350, 500, 1_000),
            row("google-drive-reorganization", 0, 130, 0, 0),
            row("Parational/litellm-platform", 0, 120, 0, 0),
            row("ultra-cockpit", 50, 150, 0, 0),
            row("RedOrca", 0, 300, 0, 0),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rev21_budget_conserves_exactly() {
        let plan = verified_rev21_plan();
        assert_eq!(plan.owners.len(), 14);
        let red_orca = plan
            .owners
            .iter()
            .find(|o| o.owner_id == "RedOrca")
            .expect("RedOrca owner present");
        assert_eq!(red_orca.gcp_uusd, MicroUsd(3_000_000));
        assert_eq!(red_orca.colab_mcu, MilliCu::ZERO);
        assert_eq!(plan.verify_conservation(), Ok(()));
    }
}
