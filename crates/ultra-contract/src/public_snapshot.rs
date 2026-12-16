//! The allowlisted snapshot for loopback HTTP surfaces (`:4010`, `:4011`, `:4012`).
//!
//! Each field is copied by name from [`CockpitSnapshot`]. Never embed a v3 view here: a field that
//! someone adds to a v3 view must not reach HTTP by itself. The text is limited to identifiers
//! and the account alias. Paths, Keychain names, cloud projects, Google subjects, error text and
//! other free text do not belong here.

use serde::{Deserialize, Serialize};
use ultra_domain::{
    FlowCredits, HardwareSpecKey, LaneKind, LeaseState, MicroUsd, MilliCu, Seconds,
};

use crate::{
    AccountSnapshotView, AdmissionBannerState, AuditEventView, CockpitSnapshot, DoctorReport,
    GateRecordView, GateStatus, LeaseView, OwnerBudgetView, PROTOCOL_VERSION_V4,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicSnapshot {
    pub protocol_version: u32,
    pub daemon_instance_id: u64,
    pub snapshot_seq: u64,
    pub captured_wall_s: i64,
    /// `None` when no account reading supports an age.
    pub ledger_age_s: Option<u64>,
    pub daemon_connected: bool,
    /// The admission banner. The reason text is not public.
    pub admission_state: AdmissionBannerState,
    pub reconciliation_pending: bool,
    pub active_leases: Vec<PublicLeaseView>,
    pub accounts: Vec<PublicAccountView>,
    pub owners: Vec<PublicOwnerBudgetView>,
    pub gates: Vec<PublicGateView>,
    pub doctor: PublicDoctorSummary,
    pub settlement: PublicSettlementView,
    pub services: Vec<PublicServiceView>,
    pub colab_services: Option<PublicColabServiceView>,
    pub audit: PublicAuditSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicAccountView {
    pub profile_id: String,
    pub alias: String,
    pub short_code: String,
    pub enabled: bool,
    pub duplicate_of_profile_id: Option<String>,
    pub colab_balance_recorded: bool,
    pub colab_available_mcu: MilliCu,
    pub colab_floor_mcu: MilliCu,
    pub combined_rate_mcu_h: MilliCu,
    pub max_combined_rate_mcu_h: MilliCu,
    pub active_lease_count: u32,
    pub reconciliation_pending: bool,
    pub stale: bool,
    pub observed_wall_s: Option<i64>,
    pub g1_passed: bool,
    pub g11_passed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicLeaseView {
    pub lease_id: String,
    pub profile_id: String,
    pub owner_id: String,
    pub lane: Option<LaneKind>,
    pub hardware_key: String,
    pub state: LeaseState,
    pub rate_max_mcu_h: MilliCu,
    pub reserved_mcu: MilliCu,
    pub ttl_s: Seconds,
    pub tail_s: Seconds,
    pub created_wall_s: i64,
    pub release_confirmed_wall_s: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicOwnerBudgetView {
    pub owner_id: String,
    pub colab_used_mcu: MilliCu,
    pub colab_reserved_mcu: MilliCu,
    pub colab_remaining_mcu: MilliCu,
    pub colab_limit_mcu: MilliCu,
    pub gcp_used_uusd: MicroUsd,
    pub gcp_limit_uusd: MicroUsd,
    pub flow_video_used: FlowCredits,
    pub flow_video_limit: FlowCredits,
    pub flow_music_used: FlowCredits,
    pub flow_music_limit: FlowCredits,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicGateView {
    pub gate_id: String,
    pub status: GateStatus,
    pub verified_wall_s: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicDoctorCheckView {
    pub check_id: String,
    pub category: String,
    pub ok: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicDoctorSummary {
    pub checked_wall_s: i64,
    pub all_passed: bool,
    pub mac_loopback_ok: bool,
    pub checks: Vec<PublicDoctorCheckView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicSettlementView {
    pub cooldown_remaining_s: Option<u64>,
    pub awaiting_balance_refresh: bool,
    pub pending_command_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicServiceView {
    pub service_id: String,
    pub ok: bool,
    pub checked_wall_s: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicColabServiceView {
    pub colaboratory_enabled: bool,
    pub notebook_enabled: bool,
    pub billing_budgets_enabled: bool,
    pub colab_cli_installed: bool,
    pub checked_wall_s: Option<i64>,
}

/// Counts of the recent audit events. The event text is not public.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicAuditSummary {
    pub event_count: u32,
    /// Events with a severity other than `INFO`.
    pub attention_count: u32,
    pub latest_event_id: Option<i64>,
    pub latest_wall_s: Option<i64>,
}

fn count(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

impl From<&AccountSnapshotView> for PublicAccountView {
    fn from(account: &AccountSnapshotView) -> Self {
        Self {
            profile_id: account.profile.profile_id.clone(),
            alias: account.profile.alias.clone(),
            short_code: account.profile.short_code.clone(),
            enabled: account.profile.enabled,
            duplicate_of_profile_id: account.duplicate_of_profile_id.clone(),
            colab_balance_recorded: account.colab_balance_recorded,
            colab_available_mcu: account.colab_available_mcu,
            colab_floor_mcu: account.colab_floor_mcu,
            combined_rate_mcu_h: account.combined_rate_mcu_h,
            max_combined_rate_mcu_h: account.max_combined_rate_mcu_h,
            active_lease_count: account.active_lease_count,
            reconciliation_pending: account.reconciliation_pending,
            stale: account
                .monitor
                .as_ref()
                .is_none_or(|m| m.stale || m.storage_error),
            observed_wall_s: account.newest_observation_wall_s(),
            g1_passed: account.g1_passed,
            g11_passed: account.g11_passed,
        }
    }
}

impl From<&LeaseView> for PublicLeaseView {
    fn from(lease: &LeaseView) -> Self {
        Self {
            lease_id: lease.lease_id.clone(),
            profile_id: lease.account_id.clone(),
            owner_id: lease.owner_id.clone(),
            lane: Some(lease.lane),
            hardware_key: HardwareSpecKey::from_accelerator(lease.accelerator).canonical_key(),
            state: lease.state,
            rate_max_mcu_h: lease.rate_max_mcu_h,
            reserved_mcu: lease.reserved_mcu,
            ttl_s: lease.ttl_s,
            tail_s: lease.tail_s,
            created_wall_s: lease.created_wall_s,
            release_confirmed_wall_s: lease.release_confirmed_wall_s,
        }
    }
}

impl From<&OwnerBudgetView> for PublicOwnerBudgetView {
    fn from(owner: &OwnerBudgetView) -> Self {
        Self {
            owner_id: owner.owner_id.clone(),
            colab_used_mcu: owner.colab_used_mcu,
            colab_reserved_mcu: owner.colab_reserved_mcu,
            colab_remaining_mcu: owner.colab_remaining_mcu,
            colab_limit_mcu: owner.colab_limit_mcu,
            gcp_used_uusd: owner.gcp_used_uusd,
            gcp_limit_uusd: owner.gcp_limit_uusd,
            flow_video_used: owner.flow_video_used,
            flow_video_limit: owner.flow_video_limit,
            flow_music_used: owner.flow_music_used,
            flow_music_limit: owner.flow_music_limit,
        }
    }
}

impl From<&GateRecordView> for PublicGateView {
    fn from(gate: &GateRecordView) -> Self {
        Self {
            gate_id: gate.gate_id.clone(),
            status: gate.status,
            verified_wall_s: gate.verified_wall_s,
        }
    }
}

impl From<&DoctorReport> for PublicDoctorSummary {
    fn from(doctor: &DoctorReport) -> Self {
        Self {
            checked_wall_s: doctor.checked_wall_s,
            all_passed: doctor.all_passed,
            mac_loopback_ok: doctor.mac_loopback_ok,
            checks: doctor
                .checks
                .iter()
                .map(|check| PublicDoctorCheckView {
                    check_id: check.check_id.clone(),
                    category: check.category.clone(),
                    ok: check.ok,
                })
                .collect(),
        }
    }
}

impl From<&[AuditEventView]> for PublicAuditSummary {
    fn from(events: &[AuditEventView]) -> Self {
        Self {
            event_count: count(events.len()),
            attention_count: count(events.iter().filter(|e| e.severity != "INFO").count()),
            latest_event_id: events.iter().map(|e| e.event_id).max(),
            latest_wall_s: events.iter().map(|e| e.wall_s).max(),
        }
    }
}

impl PublicSnapshot {
    /// Copy the allowlisted fields of `snap`.
    ///
    /// For `ledger_age_s`, pass [`CockpitSnapshot::known_ledger_age_s`] or the exact value of the
    /// ledger. Do not pass `Some(snap.ledger_age_s)` without that knowledge.
    pub fn from_cockpit_snapshot(
        snap: &CockpitSnapshot,
        daemon_instance_id: u64,
        ledger_age_s: Option<u64>,
    ) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION_V4,
            daemon_instance_id,
            snapshot_seq: snap.snapshot_seq,
            captured_wall_s: snap.captured_wall_s,
            ledger_age_s,
            daemon_connected: snap.daemon_connected,
            admission_state: snap.admission_state,
            reconciliation_pending: snap.reconciliation_pending,
            active_leases: snap.active_leases.iter().map(Into::into).collect(),
            accounts: snap.accounts.iter().map(Into::into).collect(),
            owners: snap.owners.iter().map(Into::into).collect(),
            gates: snap.gates.iter().map(Into::into).collect(),
            doctor: (&snap.doctor).into(),
            settlement: PublicSettlementView {
                cooldown_remaining_s: snap.settlement.cooldown_remaining_s,
                awaiting_balance_refresh: snap.settlement.awaiting_balance_refresh,
                pending_command_count: count(snap.outbox_pending.len()),
            },
            services: snap
                .local_services
                .iter()
                .map(|probe| PublicServiceView {
                    service_id: probe.service_id.clone(),
                    ok: probe.ok,
                    checked_wall_s: probe.checked_wall_s,
                })
                .collect(),
            colab_services: snap.colab_api.as_ref().map(|api| PublicColabServiceView {
                colaboratory_enabled: api.colaboratory_enabled,
                notebook_enabled: api.notebook_enabled,
                billing_budgets_enabled: api.billing_budgets_enabled,
                colab_cli_installed: api.colab_cli_installed,
                checked_wall_s: api.checked_wall_s,
            }),
            audit: snap.recent_events.as_slice().into(),
        }
    }
}

#[cfg(test)]
mod tests;
