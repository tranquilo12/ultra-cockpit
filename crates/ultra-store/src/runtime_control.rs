//! Release 2.0 ledger operations (schema v6): verified Colab readings, monthly settlement, the
//! hardware catalogue, one-time approvals, provider operations and partitioned gate evidence.
//!
//! Every write is one `BEGIN IMMEDIATE` transaction. The connection keeps `synchronous = FULL`.

use std::collections::HashSet;

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use ultra_contract::{ApprovalKind, ColabCheck, GateStatus, ProviderOperationState};
use ultra_domain::{
    HardwareCatalogEntry, HardwareSpecKey, LeaseBurnEstimate, LeaseState, MilliCu, Seconds,
    SettlementAttribution, SleepPolicy, WorkloadProfile, attribute_monthly_settlement,
    can_transition_to_voided, verified_rev21_plan,
};

use crate::{LedgerWriter, StoreError, append_audit_event};

/// UTC calendar month of a Unix time, as `YYYY-MM`.
pub fn budget_period_utc(wall_s: i64) -> String {
    // Proleptic Gregorian civil date from a day count (H. Hinnant, "civil_from_days").
    let z = wall_s.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    // Months counted from March, so that the leap day is the last day of the year.
    let month_from_march = (5 * day_of_year + 2) / 153;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}")
}

/// A successful account reading that passed every check of
/// [`LedgerWriter::latest_verified_colab_reading`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedColabReading {
    pub balance_mcu: MilliCu,
    pub rate_mcu_h: MilliCu,
    pub active_assignments: u32,
    pub checked_wall_s: i64,
    /// `None` when the runtime list was not read. Missing is not zero.
    pub runtimes_listed_count: Option<u32>,
}

/// Check counts of one time window. The caller sets the reliability threshold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CheckReliability {
    pub checks: u32,
    pub successes: u32,
}

/// How a settlement window resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionBranch {
    ProRata,
    EstimatedPlusUnattributed,
    UnresolvedHold,
}

impl ResolutionBranch {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProRata => "PRO_RATA",
            Self::EstimatedPlusUnattributed => "ESTIMATED_PLUS_UNATTRIBUTED",
            Self::UnresolvedHold => "UNRESOLVED_HOLD",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        [
            Self::ProRata,
            Self::EstimatedPlusUnattributed,
            Self::UnresolvedHold,
        ]
        .into_iter()
        .find(|branch| branch.as_str() == s)
    }
}

/// Released leases of one verified subject and the balance change that they must explain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettlementWindow {
    /// A repeat of the same window with the same key returns the first outcome.
    pub idempotency_key: String,
    pub verified_subject_id: String,
    pub leases: Vec<LeaseBurnEstimate>,
    /// Balance decrease of the window. A negative value (deposit or refund) is refused.
    pub observed_delta_mcu: i64,
    pub total_active_duration_s: u64,
    pub wall_s: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettlementOutcome {
    pub branch: ResolutionBranch,
    pub attribution: SettlementAttribution,
}

/// One approval, as the person confirmed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewApproval {
    pub approval_id: String,
    pub kind: ApprovalKind,
    pub profile_id: String,
    pub verified_subject_id: String,
    pub owner_id: String,
    pub hardware_key: String,
    pub workload: WorkloadProfile,
    pub sleep_policy: SleepPolicy,
    /// Required for a calibration: the hash of the one diagnostic program that can run.
    pub diagnostic_sha256: Option<String>,
    pub max_ttl_s: Seconds,
    pub max_reservation_mcu: MilliCu,
    pub created_wall_s: i64,
    pub expires_wall_s: i64,
    pub human_auth_nonce: String,
    pub canonical_request_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderOpKind {
    Create,
    Delete,
}

impl ProviderOpKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Create => "CREATE",
            Self::Delete => "DELETE",
        }
    }
}

/// Alias of the contract state, under the name that the ledger uses.
pub type ProviderOpState = ProviderOperationState;

/// One step of a provider create or delete request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderOperationRecord<'a> {
    pub lease_id: &'a str,
    pub op_kind: ProviderOpKind,
    pub request_id: &'a str,
    pub runtime_id: &'a str,
    pub operation_name: Option<&'a str>,
    pub state: ProviderOperationState,
    pub http_status: Option<u16>,
    pub wall_s: i64,
}

/// Gate evidence writers that [`LedgerWriter::is_gate_current_v6`] trusts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustedGateSource {
    DaemonInternal,
    CalibrationExecutor,
}

impl TrustedGateSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DaemonInternal => "DAEMON_INTERNAL",
            Self::CalibrationExecutor => "CALIBRATION_EXECUTOR",
        }
    }
}

/// One gate result with the partition that it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateEvidenceRecord<'a> {
    pub profile_id: &'a str,
    pub gate_id: &'a str,
    pub status: GateStatus,
    pub tail_s_unlocked: Option<u64>,
    pub evidence_summary: &'a str,
    pub detail: &'a str,
    pub verified_wall_s: i64,
    pub verified_subject_id: &'a str,
    pub hardware_key: Option<&'a str>,
    pub image_version: Option<&'a str>,
    pub policy_rev: u32,
    pub expires_wall_s: Option<i64>,
    pub evidence_hash: &'a str,
    pub source: TrustedGateSource,
}

const fn op_state_str(state: ProviderOperationState) -> &'static str {
    match state {
        ProviderOperationState::Intent => "INTENT",
        ProviderOperationState::Sent => "SENT",
        ProviderOperationState::Accepted => "ACCEPTED",
        ProviderOperationState::Succeeded => "SUCCEEDED",
        ProviderOperationState::Failed => "FAILED",
        ProviderOperationState::Ambiguous => "AMBIGUOUS",
    }
}

/// Ledger text of a workload. `AccountMonitor` never owns a lease.
fn workload_str(workload: WorkloadProfile) -> Result<&'static str, StoreError> {
    Ok(match workload {
        WorkloadProfile::AccountMonitor => {
            return Err(StoreError::Domain(
                "the account monitor profile does not use a runtime".into(),
            ));
        }
        WorkloadProfile::InteractiveCompute => "INTERACTIVE_COMPUTE",
        WorkloadProfile::SupervisedExecution => "SUPERVISED_EXECUTION",
        WorkloadProfile::UnattendedExecution => "UNATTENDED_EXECUTION",
        WorkloadProfile::ExternalStorage => "EXTERNAL_STORAGE",
        WorkloadProfile::AgentExecution => "AGENT_EXECUTION",
        WorkloadProfile::Calibration => "CALIBRATION",
    })
}

const fn sleep_policy_str(policy: SleepPolicy) -> &'static str {
    match policy {
        SleepPolicy::StopOnSleep => "STOP_ON_SLEEP",
        SleepPolicy::KeepRunning => "KEEP_RUNNING",
    }
}

/// A 64-character hexadecimal text: a verified subject or a SHA-256.
fn require_hex64(value: &str, what: &str) -> Result<(), StoreError> {
    if value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(StoreError::Domain(format!(
            "{what} must be 64 hexadecimal characters"
        )))
    }
}

/// A wrong period text would find no booked use, so it is refused.
fn require_period(period: &str) -> Result<(), StoreError> {
    let bytes = period.as_bytes();
    let well_formed = bytes.len() == 7
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && matches!(period[5..].parse::<u8>(), Ok(1..=12));
    if well_formed {
        Ok(())
    } else {
        Err(StoreError::Domain(format!(
            "budget period must be YYYY-MM, not {period:?}"
        )))
    }
}

/// `(create_operation_sent, proven_non_creating_refusal)` of a lease, for
/// [`can_transition_to_voided`]. It uses the same predicate as the `cs_monotone` trigger.
pub(crate) fn create_evidence(
    tx: &Transaction<'_>,
    lease_id: &str,
) -> Result<(bool, bool), StoreError> {
    let (sent, unproven): (bool, bool) = tx.query_row(
        "SELECT
            EXISTS(SELECT 1 FROM provider_operations
                   WHERE lease_id = ?1 AND op_kind = 'CREATE' AND state <> 'INTENT'),
            EXISTS(SELECT 1 FROM provider_operations
                   WHERE lease_id = ?1 AND op_kind = 'CREATE'
                     AND NOT (state = 'INTENT'
                              OR (state = 'FAILED' AND definite_non_creating_refusal = 1)))",
        params![lease_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((sent, sent && !unproven))
}

/// A voided lease must never dispatch its start effect.
pub(crate) fn close_unsent_start(
    tx: &Transaction<'_>,
    lease_id: &str,
    wall_s: i64,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE effect_outbox SET status = 'ACKED', updated_wall_s = ?2
         WHERE lease_id = ?1 AND effect_kind = 'START_RUNTIME' AND status <> 'ACKED'",
        params![lease_id, wall_s],
    )?;
    Ok(())
}

/// Lease fields that a settlement reads.
struct SettlingLease {
    profile_id: String,
    owner_id: String,
    reserved_mcu: i64,
    created_wall_s: i64,
    state: String,
    verified_subject_id: Option<String>,
}

/// An earlier settlement row of a lease.
struct PriorSettlement {
    resolved_wall_s: Option<i64>,
    estimated_mcu: i64,
    unresolved_mcu: i64,
    budget_period: String,
}

impl LedgerWriter {
    /// The reading of the newest check of a profile, or `None` if that check does not qualify.
    ///
    /// The newest check must be a success, must belong to `expected_subject_id` and must be at
    /// most `max_age_s` old. An older success never replaces a newer failure, and the seeded
    /// balance columns are never used.
    pub fn latest_verified_colab_reading(
        &self,
        profile_id: &str,
        expected_subject_id: &str,
        now_wall_s: i64,
        max_age_s: u64,
    ) -> Result<Option<VerifiedColabReading>, StoreError> {
        // Take the newest row first, then judge it. A filter on `success` would bring back an
        // older reading.
        let row = self
            .conn
            .prepare_cached(
                "SELECT success, account_id, checked_wall_s, payload FROM colab_checks
                 WHERE profile_id = ?1 ORDER BY seq DESC LIMIT 1",
            )?
            .query_row(params![profile_id], |r| {
                Ok((
                    r.get::<_, bool>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .optional()?;
        let Some((success, account_id, checked_wall_s, payload)) = row else {
            return Ok(None);
        };
        let age = now_wall_s.saturating_sub(checked_wall_s);
        if !success
            || expected_subject_id.is_empty()
            || account_id.as_deref() != Some(expected_subject_id)
            || age < 0
            || age.unsigned_abs() > max_age_s
        {
            return Ok(None);
        }
        let check: ColabCheck = serde_json::from_str(&payload)?;
        if check.issue.is_some() || check.account_id.as_deref() != Some(expected_subject_id) {
            return Ok(None);
        }
        let runtimes_listed_count = check
            .inventory
            .runtimes
            .as_ref()
            .map(|list| u32::try_from(list.len()).unwrap_or(u32::MAX));
        Ok(check.reading.map(|reading| VerifiedColabReading {
            balance_mcu: reading.balance_mcu,
            rate_mcu_h: reading.rate_mcu_h,
            active_assignments: reading.active_assignments,
            checked_wall_s,
            runtimes_listed_count,
        }))
    }

    /// Count the checks of a profile in the last `window_s`. A check without an identity counts
    /// as a failure of the expected subject.
    pub fn colab_check_reliability(
        &self,
        profile_id: &str,
        expected_subject_id: &str,
        now_wall_s: i64,
        window_s: u64,
    ) -> Result<CheckReliability, StoreError> {
        let since = now_wall_s.saturating_sub(i64::try_from(window_s).unwrap_or(i64::MAX));
        let (checks, successes): (i64, i64) = self.conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(success), 0) FROM colab_checks
             WHERE profile_id = ?1 AND (account_id = ?2 OR account_id IS NULL)
               AND checked_wall_s >= ?3 AND checked_wall_s <= ?4",
            params![profile_id, expected_subject_id, since, now_wall_s],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(CheckReliability {
            checks: u32::try_from(checks).unwrap_or(u32::MAX),
            successes: u32::try_from(successes).unwrap_or(u32::MAX),
        })
    }

    /// Attribute one balance change to released leases, and book the result.
    ///
    /// Settled use goes to the owner budget, a lagging estimate stays held as unresolved use, and
    /// use above all estimates goes to the subject as unattributed use. A lease is booked in the
    /// month of its creation. Unattributed use is booked in the month of `window.wall_s`.
    pub fn settle_monthly_window(
        &mut self,
        window: &SettlementWindow,
    ) -> Result<SettlementOutcome, StoreError> {
        require_hex64(&window.verified_subject_id, "verified subject")?;
        if window.idempotency_key.is_empty() || window.wall_s < 0 {
            return Err(StoreError::Domain(
                "a settlement needs an idempotency key and a valid time".into(),
            ));
        }
        let mut seen = HashSet::new();
        if let Some(twice) = window
            .leases
            .iter()
            .find(|l| !seen.insert(l.lease_id.as_str()))
        {
            return Err(StoreError::Domain(format!(
                "lease {} is listed twice in one settlement window",
                twice.lease_id
            )));
        }

        let key = format!("settle:{}", window.idempotency_key);
        let command = serde_json::to_string(&(
            &window.verified_subject_id,
            &window.leases,
            window.observed_delta_mcu,
            window.total_active_duration_s,
        ))?;
        let command_sha256 = hex::encode(Sha256::digest(command.as_bytes()));

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let replay: Option<(String, String)> = tx
            .query_row(
                "SELECT command_sha256, response_json FROM idempotency_keys
                 WHERE idempotency_key = ?1",
                params![key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((sha, response)) = replay {
            if sha != command_sha256 {
                return Err(StoreError::IdempotencyConflict(key));
            }
            let (branch, attribution): (String, SettlementAttribution) =
                serde_json::from_str(&response)?;
            let branch = ResolutionBranch::parse(&branch)
                .ok_or_else(|| StoreError::Domain(format!("unknown branch {branch}")))?;
            return Ok(SettlementOutcome {
                branch,
                attribution,
            });
        }

        let attribution = attribute_monthly_settlement(
            &window.leases,
            window.observed_delta_mcu,
            window.total_active_duration_s,
        )
        .map_err(|e| StoreError::Domain(e.to_string()))?;
        let branch = if window.observed_delta_mcu == 0 {
            ResolutionBranch::UnresolvedHold
        } else if attribution.unattributed_mcu.0 > 0 {
            ResolutionBranch::EstimatedPlusUnattributed
        } else {
            ResolutionBranch::ProRata
        };
        let held = branch == ResolutionBranch::UnresolvedHold;

        for (estimate, share) in window.leases.iter().zip(&attribution.leases) {
            let lease_id = estimate.lease_id.as_str();
            let lease = tx
                .query_row(
                    "SELECT profile_id, owner_id, reserved_mcu, created_wall_s, state,
                            verified_subject_id
                     FROM leases WHERE lease_id = ?1",
                    params![lease_id],
                    |r| {
                        Ok(SettlingLease {
                            profile_id: r.get(0)?,
                            owner_id: r.get(1)?,
                            reserved_mcu: r.get(2)?,
                            created_wall_s: r.get(3)?,
                            state: r.get(4)?,
                            verified_subject_id: r.get(5)?,
                        })
                    },
                )
                .optional()?
                .ok_or_else(|| StoreError::LeaseNotFound(lease_id.to_string()))?;
            if !matches!(
                lease.state.as_str(),
                "RELEASE_CONFIRMED" | "SETTLING" | "RELEASED"
            ) {
                return Err(StoreError::Domain(format!(
                    "lease {lease_id} is {}: the provider did not confirm its release",
                    lease.state
                )));
            }
            if lease.verified_subject_id.as_deref() != Some(window.verified_subject_id.as_str()) {
                return Err(StoreError::Domain(format!(
                    "lease {lease_id} does not belong to the subject of this window"
                )));
            }
            let prior = tx
                .query_row(
                    "SELECT resolved_wall_s, estimated_mcu, unresolved_mcu, budget_period
                     FROM settlements WHERE lease_id = ?1",
                    params![lease_id],
                    |r| {
                        Ok(PriorSettlement {
                            resolved_wall_s: r.get(0)?,
                            estimated_mcu: r.get(1)?,
                            unresolved_mcu: r.get(2)?,
                            budget_period: r.get(3)?,
                        })
                    },
                )
                .optional()?;
            let settled = share.settled_mcu.0;
            let unresolved = if held { estimate.estimated_burn.0 } else { 0 };
            let resolved_wall_s = (!held).then_some(window.wall_s);
            let (period, held_before) = match prior {
                None => {
                    let period = budget_period_utc(lease.created_wall_s);
                    tx.execute(
                        "INSERT INTO settlements(
                            settlement_id, lease_id, profile_id, verified_subject_id, owner_id,
                            budget_period, reserved_mcu, estimated_mcu, observed_delta_mcu,
                            settled_mcu, unresolved_mcu, unattributed_mcu, resolution_branch,
                            created_wall_s, resolved_wall_s
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, ?12, ?13, ?14)",
                        params![
                            format!("settle:{lease_id}"),
                            lease_id,
                            lease.profile_id,
                            window.verified_subject_id,
                            lease.owner_id,
                            period,
                            lease.reserved_mcu,
                            estimate.estimated_burn.0,
                            window.observed_delta_mcu,
                            settled,
                            unresolved,
                            branch.as_str(),
                            window.wall_s,
                            resolved_wall_s,
                        ],
                    )?;
                    (period, 0)
                }
                Some(prior) => {
                    if prior.resolved_wall_s.is_some() {
                        return Err(StoreError::IdempotencyConflict(format!(
                            "lease {lease_id} is already settled"
                        )));
                    }
                    // A smaller estimate would release the hold without balance evidence.
                    if prior.estimated_mcu != estimate.estimated_burn.0 {
                        return Err(StoreError::Domain(format!(
                            "lease {lease_id} holds {} mCU; a held estimate cannot change",
                            prior.estimated_mcu
                        )));
                    }
                    tx.execute(
                        "UPDATE settlements SET observed_delta_mcu = ?2, settled_mcu = ?3,
                                unresolved_mcu = ?4, resolution_branch = ?5, resolved_wall_s = ?6
                         WHERE lease_id = ?1",
                        params![
                            lease_id,
                            window.observed_delta_mcu,
                            settled,
                            unresolved,
                            branch.as_str(),
                            resolved_wall_s,
                        ],
                    )?;
                    (prior.budget_period, prior.unresolved_mcu)
                }
            };
            tx.execute(
                "INSERT OR IGNORE INTO owner_monthly_usage(budget_period, owner_id, updated_wall_s)
                 VALUES (?1, ?2, ?3)",
                params![period, lease.owner_id, window.wall_s],
            )?;
            tx.execute(
                "UPDATE owner_monthly_usage
                 SET settled_mcu = settled_mcu + ?3, unresolved_mcu = unresolved_mcu + ?4,
                     updated_wall_s = ?5
                 WHERE budget_period = ?1 AND owner_id = ?2",
                params![
                    period,
                    lease.owner_id,
                    settled,
                    unresolved - held_before,
                    window.wall_s
                ],
            )?;
            tx.execute(
                "UPDATE owner_budgets SET colab_used_mcu = colab_used_mcu + ?2 WHERE owner_id = ?1",
                params![lease.owner_id, settled],
            )?;
        }

        if attribution.unattributed_mcu.0 > 0 {
            let period = budget_period_utc(window.wall_s);
            tx.execute(
                "INSERT OR IGNORE INTO subject_monthly_unattributed(
                    budget_period, verified_subject_id, updated_wall_s
                 ) VALUES (?1, ?2, ?3)",
                params![period, window.verified_subject_id, window.wall_s],
            )?;
            tx.execute(
                "UPDATE subject_monthly_unattributed
                 SET unattributed_mcu = unattributed_mcu + ?3, updated_wall_s = ?4
                 WHERE budget_period = ?1 AND verified_subject_id = ?2",
                params![
                    period,
                    window.verified_subject_id,
                    attribution.unattributed_mcu.0,
                    window.wall_s
                ],
            )?;
        }

        tx.execute(
            "INSERT INTO idempotency_keys(idempotency_key, command_sha256, response_json, created_wall_s)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                key,
                command_sha256,
                serde_json::to_string(&(branch.as_str(), &attribution))?,
                window.wall_s
            ],
        )?;
        append_audit_event(
            &tx,
            window.wall_s,
            if held { "WARN" } else { "INFO" },
            &format!(
                "Settlement {} -> {} ({} lease(s), delta {} mCU, unattributed {} mCU)",
                window.idempotency_key,
                branch.as_str(),
                window.leases.len(),
                window.observed_delta_mcu,
                attribution.unattributed_mcu.0
            ),
        )?;
        tx.commit()?;
        Ok(SettlementOutcome {
            branch,
            attribution,
        })
    }

    /// What one project can still reserve in a month, over all accounts.
    ///
    /// The limit, less the settled and unresolved use of the month, less the part of each open
    /// reservation that no settlement row books yet.
    pub fn owner_remaining_mcu_for_period(
        &self,
        owner_id: &str,
        budget_period: &str,
    ) -> Result<MilliCu, StoreError> {
        require_period(budget_period)?;
        let limit: i64 = self
            .conn
            .query_row(
                "SELECT colab_limit_mcu FROM owner_budgets WHERE owner_id = ?1",
                params![owner_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| StoreError::OwnerNotFound(owner_id.to_string()))?;
        let booked: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(settled_mcu + unresolved_mcu), 0) FROM owner_monthly_usage
             WHERE owner_id = ?1 AND budget_period = ?2",
            params![owner_id, budget_period],
            |r| r.get(0),
        )?;
        let open: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(MAX(
                    l.reserved_mcu - COALESCE(s.settled_mcu + s.unresolved_mcu, 0), 0)), 0)
             FROM leases l LEFT JOIN settlements s ON s.lease_id = l.lease_id
             WHERE l.owner_id = ?1 AND l.state NOT IN ('RELEASED','VOIDED')",
            params![owner_id],
            |r| r.get(0),
        )?;
        Ok(MilliCu(
            limit.saturating_sub(booked).saturating_sub(open).max(0),
        ))
    }

    /// What remains of the 920 CU early ceiling of one verified subject in a month.
    ///
    /// Settled use, unresolved use, open reservations and unattributed use all count. An open
    /// lease without a subject counts against every subject.
    pub fn subject_early_remaining_mcu_for_period(
        &self,
        verified_subject_id: &str,
        budget_period: &str,
    ) -> Result<MilliCu, StoreError> {
        require_hex64(verified_subject_id, "verified subject")?;
        require_period(budget_period)?;
        let used: i64 = self.conn.query_row(
            "SELECT
                (SELECT COALESCE(SUM(settled_mcu + unresolved_mcu), 0) FROM settlements
                  WHERE verified_subject_id = ?1 AND budget_period = ?2)
              + (SELECT COALESCE(SUM(unattributed_mcu), 0) FROM subject_monthly_unattributed
                  WHERE verified_subject_id = ?1 AND budget_period = ?2)
              + (SELECT COALESCE(SUM(MAX(
                        l.reserved_mcu - COALESCE(s.settled_mcu + s.unresolved_mcu, 0), 0)), 0)
                   FROM leases l LEFT JOIN settlements s ON s.lease_id = l.lease_id
                  WHERE (l.verified_subject_id = ?1 OR l.verified_subject_id IS NULL)
                    AND l.state NOT IN ('RELEASED','VOIDED'))",
            params![verified_subject_id, budget_period],
            |r| r.get(0),
        )?;
        let cap = verified_rev21_plan().colab_early_active_mcu.0;
        Ok(MilliCu(cap.saturating_sub(used).max(0)))
    }

    /// Insert or replace one catalogue row. The row keeps no earlier calibration.
    pub fn upsert_hardware_catalog(
        &mut self,
        entry: &HardwareCatalogEntry,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        entry
            .validate()
            .map_err(|e| StoreError::Domain(e.to_string()))?;
        let key = entry.spec_key.canonical_key();
        if HardwareSpecKey::parse_canonical(&key).as_ref() != Some(&entry.spec_key) {
            return Err(StoreError::Domain(format!("invalid hardware key: {key}")));
        }
        let vram = entry
            .observed_vram_mb
            .map(i64::try_from)
            .transpose()
            .map_err(|_| StoreError::Domain("observed VRAM is out of range".into()))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO hardware_catalog(
                hardware_key, variant, accelerator, shape, lane, eligible, allocatable,
                calibrated_rate_mcu_h, observed_vram_mb, rate_observed_wall_s, updated_wall_s
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(hardware_key) DO UPDATE SET
                lane = excluded.lane,
                eligible = excluded.eligible,
                allocatable = excluded.allocatable,
                calibrated_rate_mcu_h = excluded.calibrated_rate_mcu_h,
                observed_vram_mb = excluded.observed_vram_mb,
                rate_observed_wall_s = excluded.rate_observed_wall_s,
                updated_wall_s = excluded.updated_wall_s",
            params![
                key,
                entry.spec_key.variant,
                entry.spec_key.accelerator,
                entry.spec_key.shape,
                entry.lane.map(|lane| lane.as_str()),
                entry.eligible,
                entry.allocatable,
                entry.calibrated_rate_mcu_h.map(|rate| rate.0),
                vram,
                entry.rate_observed_wall_s,
                wall_s,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Store an approval that the person confirmed.
    pub fn issue_approval(&mut self, approval: &NewApproval) -> Result<(), StoreError> {
        require_hex64(&approval.verified_subject_id, "verified subject")?;
        require_hex64(&approval.canonical_request_sha256, "request hash")?;
        let workload = workload_str(approval.workload)?;
        let calibration = approval.kind == ApprovalKind::Calibration;
        if calibration != (approval.workload == WorkloadProfile::Calibration) {
            return Err(StoreError::Domain(
                "only a calibration approval can use the calibration workload".into(),
            ));
        }
        match &approval.diagnostic_sha256 {
            Some(sha) => require_hex64(sha, "diagnostic hash")?,
            None if calibration => {
                return Err(StoreError::Domain(
                    "a calibration approval needs its diagnostic hash".into(),
                ));
            }
            None => {}
        }
        let ttl = i64::try_from(approval.max_ttl_s.0)
            .map_err(|_| StoreError::Domain("approval TTL is out of range".into()))?;
        if approval.approval_id.is_empty()
            || approval.human_auth_nonce.is_empty()
            || HardwareSpecKey::parse_canonical(&approval.hardware_key).is_none()
            || approval.expires_wall_s <= approval.created_wall_s
        {
            return Err(StoreError::Domain("invalid approval".into()));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO approvals(
                approval_id, kind, profile_id, verified_subject_id, owner_id, hardware_key,
                workload_profile, sleep_policy, diagnostic_sha256, max_ttl_s, max_reservation_mcu,
                created_wall_s, expires_wall_s, human_auth_nonce, canonical_request_sha256
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                approval.approval_id,
                if calibration {
                    "CALIBRATION"
                } else {
                    "RUNTIME"
                },
                approval.profile_id,
                approval.verified_subject_id,
                approval.owner_id,
                approval.hardware_key,
                workload,
                sleep_policy_str(approval.sleep_policy),
                approval.diagnostic_sha256,
                ttl,
                approval.max_reservation_mcu.0,
                approval.created_wall_s,
                approval.expires_wall_s,
                approval.human_auth_nonce,
                approval.canonical_request_sha256,
            ],
        )?;
        append_audit_event(
            &tx,
            approval.created_wall_s,
            "INFO",
            &format!(
                "Approval {} issued for {} ({})",
                approval.approval_id, approval.owner_id, approval.hardware_key
            ),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Bind a one-time approval to the `RESERVED` lease that it authorizes.
    ///
    /// The lease must match every binding of the approval. A repeat for the same lease succeeds.
    pub fn consume_approval(
        &mut self,
        approval_id: &str,
        lease_id: &str,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (consumed_by, revoked, expires): (Option<String>, Option<i64>, i64) = tx
            .query_row(
                "SELECT consumed_by_lease_id, revoked_wall_s, expires_wall_s
                 FROM approvals WHERE approval_id = ?1",
                params![approval_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::Domain(format!("unknown approval {approval_id}")))?;
        match consumed_by {
            Some(used) if used == lease_id => return Ok(()),
            Some(_) => {
                return Err(StoreError::IdempotencyConflict(format!(
                    "approval {approval_id} is already consumed"
                )));
            }
            None => {}
        }
        if revoked.is_some() || wall_s >= expires {
            return Err(StoreError::Domain(format!(
                "approval {approval_id} is revoked or expired"
            )));
        }
        // Each column of the result is one binding, in the order of `BINDINGS`.
        const BINDINGS: [&str; 11] = [
            "profile_id",
            "verified_subject_id",
            "owner_id",
            "hardware_key",
            "workload_profile",
            "sleep_policy",
            "max_ttl_s",
            "max_reservation_mcu",
            "state",
            "stop_latch",
            "quarantine_or_approval",
        ];
        let failed: Option<usize> = tx
            .query_row(
                "SELECT l.profile_id = a.profile_id,
                        l.verified_subject_id IS a.verified_subject_id,
                        l.owner_id = a.owner_id,
                        l.hardware_key = a.hardware_key,
                        l.workload_profile = a.workload_profile,
                        l.sleep_policy = a.sleep_policy,
                        l.ttl_s <= a.max_ttl_s,
                        l.reserved_mcu <= a.max_reservation_mcu,
                        l.state = 'RESERVED',
                        l.stop_requested_wall_s IS NULL,
                        l.quarantined = 0 AND l.approval_id IS NULL
                 FROM leases l JOIN approvals a ON a.approval_id = ?1
                 WHERE l.lease_id = ?2",
                params![approval_id, lease_id],
                |r| {
                    for index in 0..BINDINGS.len() {
                        if !r.get::<_, bool>(index)? {
                            return Ok(Some(index));
                        }
                    }
                    Ok(None)
                },
            )
            .optional()?
            .ok_or_else(|| StoreError::LeaseNotFound(lease_id.to_string()))?;
        if let Some(index) = failed {
            return Err(StoreError::Domain(format!(
                "lease {lease_id} does not match approval {approval_id}: {}",
                BINDINGS[index]
            )));
        }
        tx.execute(
            "UPDATE approvals SET consumed_by_lease_id = ?2, consumed_wall_s = ?3
             WHERE approval_id = ?1",
            params![approval_id, lease_id, wall_s],
        )?;
        tx.execute(
            "UPDATE leases SET approval_id = ?2 WHERE lease_id = ?1",
            params![lease_id, approval_id],
        )?;
        append_audit_event(
            &tx,
            wall_s,
            "INFO",
            &format!("Approval {approval_id} consumed by lease {lease_id}"),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Record one step of a provider request. The first step of a `request_id` is its intent,
    /// which must be durable before the request leaves the Mac. Returns `op_id`.
    ///
    /// A stopped or finished lease gets no new create, and its unsent create cannot be sent.
    pub fn record_provider_operation(
        &mut self,
        record: &ProviderOperationRecord<'_>,
    ) -> Result<i64, StoreError> {
        if record.request_id.is_empty() || record.runtime_id.is_empty() {
            return Err(StoreError::Domain(
                "a provider operation needs a request ID and a runtime ID".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (state, latched): (String, bool) = tx
            .query_row(
                "SELECT state, stop_requested_wall_s IS NOT NULL FROM leases WHERE lease_id = ?1",
                params![record.lease_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::LeaseNotFound(record.lease_id.to_string()))?;
        let may_create = !latched && matches!(state.as_str(), "RESERVED" | "STARTING");
        let create = record.op_kind == ProviderOpKind::Create;
        let refuse_create = || {
            StoreError::Domain(format!(
                "lease {} is {state}{}: no create can start",
                record.lease_id,
                if latched { " and stop latched" } else { "" }
            ))
        };

        let existing: Option<(i64, String, String, String, String)> = tx
            .query_row(
                "SELECT op_id, lease_id, op_kind, runtime_id, state
                 FROM provider_operations WHERE request_id = ?1",
                params![record.request_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let op_id = match existing {
            None => {
                if record.state != ProviderOperationState::Intent {
                    return Err(StoreError::Domain(
                        "record the intent before any other step of a request".into(),
                    ));
                }
                if create {
                    if !may_create {
                        return Err(refuse_create());
                    }
                    // A second create while one can still exist would risk a second runtime.
                    let open: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM provider_operations
                         WHERE lease_id = ?1 AND op_kind = 'CREATE' AND state <> 'FAILED')",
                        params![record.lease_id],
                        |r| r.get(0),
                    )?;
                    if open {
                        return Err(StoreError::IdempotencyConflict(format!(
                            "lease {} already has a create operation",
                            record.lease_id
                        )));
                    }
                }
                tx.execute(
                    "INSERT INTO provider_operations(
                        lease_id, op_kind, request_id, runtime_id, operation_name, state,
                        http_status, created_wall_s, updated_wall_s
                     ) VALUES (?1, ?2, ?3, ?4, ?5, 'INTENT', ?6, ?7, ?7)",
                    params![
                        record.lease_id,
                        record.op_kind.as_str(),
                        record.request_id,
                        record.runtime_id,
                        record.operation_name,
                        record.http_status,
                        record.wall_s,
                    ],
                )?;
                tx.last_insert_rowid()
            }
            Some((op_id, lease_id, kind, runtime_id, previous)) => {
                if lease_id != record.lease_id
                    || kind != record.op_kind.as_str()
                    || runtime_id != record.runtime_id
                {
                    return Err(StoreError::IdempotencyConflict(format!(
                        "request {} belongs to another operation",
                        record.request_id
                    )));
                }
                if create
                    && previous == "INTENT"
                    && record.state == ProviderOperationState::Sent
                    && !may_create
                {
                    return Err(refuse_create());
                }
                tx.execute(
                    "UPDATE provider_operations SET state = ?2,
                            operation_name = COALESCE(?3, operation_name),
                            http_status = COALESCE(?4, http_status),
                            updated_wall_s = ?5
                     WHERE op_id = ?1",
                    params![
                        op_id,
                        op_state_str(record.state),
                        record.operation_name,
                        record.http_status,
                        record.wall_s,
                    ],
                )?;
                op_id
            }
        };
        append_audit_event(
            &tx,
            record.wall_s,
            if record.state == ProviderOperationState::Ambiguous {
                "WARN"
            } else {
                "INFO"
            },
            &format!(
                "Provider {} for lease {} -> {}",
                record.op_kind.as_str(),
                record.lease_id,
                op_state_str(record.state)
            ),
        )?;
        tx.commit()?;
        Ok(op_id)
    }

    /// The provider answered the create request itself with a 4xx that proves nothing was
    /// created. Record the refusal and void the lease in one transaction. Returns the lease ID.
    ///
    /// Statuses 408 and 409 are refused: a timeout or a conflict does not prove absence.
    pub fn mark_operation_definite_refusal_and_void_lease(
        &mut self,
        request_id: &str,
        http_status: u16,
        wall_s: i64,
    ) -> Result<String, StoreError> {
        if !(400..500).contains(&http_status) || matches!(http_status, 408 | 409) {
            return Err(StoreError::Domain(format!(
                "HTTP {http_status} does not prove that nothing was created"
            )));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (lease_id, kind, state, definite): (String, String, String, bool) = tx
            .query_row(
                "SELECT lease_id, op_kind, state, definite_non_creating_refusal
                 FROM provider_operations WHERE request_id = ?1",
                params![request_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .ok_or_else(|| StoreError::Domain(format!("unknown request {request_id}")))?;
        let (lease_state, quarantined): (String, bool) = tx.query_row(
            "SELECT state, quarantined FROM leases WHERE lease_id = ?1",
            params![lease_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let from = LeaseState::parse(&lease_state)
            .ok_or_else(|| StoreError::Domain(format!("unknown state {lease_state}")))?;
        if definite && from == LeaseState::Voided {
            return Ok(lease_id);
        }
        if kind != "CREATE" || !matches!(state.as_str(), "INTENT" | "SENT") {
            return Err(StoreError::Domain(format!(
                "a {kind} in state {state} cannot be a definite refusal of a create"
            )));
        }
        tx.execute(
            "UPDATE provider_operations SET state = 'FAILED', definite_non_creating_refusal = 1,
                    http_status = ?2, updated_wall_s = ?3
             WHERE request_id = ?1",
            params![request_id, http_status, wall_s],
        )?;
        let (sent, refused) = create_evidence(&tx, &lease_id)?;
        if quarantined || !can_transition_to_voided(from, sent, refused) {
            return Err(StoreError::Domain(format!(
                "lease {lease_id} in state {lease_state} cannot be voided"
            )));
        }
        tx.execute(
            "UPDATE leases SET state = 'VOIDED' WHERE lease_id = ?1",
            params![lease_id],
        )?;
        close_unsent_start(&tx, &lease_id, wall_s)?;
        append_audit_event(
            &tx,
            wall_s,
            "WARN",
            &format!("Lease {lease_id} -> VOIDED: create refused with HTTP {http_status}"),
        )?;
        tx.commit()?;
        Ok(lease_id)
    }

    /// Append one partitioned gate result. Returns its sequence number.
    pub fn record_gate_evidence_v6(
        &mut self,
        record: &GateEvidenceRecord<'_>,
    ) -> Result<i64, StoreError> {
        require_hex64(record.verified_subject_id, "verified subject")?;
        let present = |value: Option<&str>| value.is_some_and(|v| !v.is_empty());
        // A result without its partition key would never be read, so a failure would be lost.
        let unbound = match record.gate_id {
            "G1" | "G11" => !present(record.hardware_key),
            "G4" => !present(record.image_version),
            _ => false,
        };
        if unbound || record.evidence_hash.is_empty() {
            return Err(StoreError::Domain(format!(
                "gate {} evidence needs its hash and partition key",
                record.gate_id
            )));
        }
        let tail = record
            .tail_s_unlocked
            .map(i64::try_from)
            .transpose()
            .map_err(|_| StoreError::Domain("gate tail is out of range".into()))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO account_gate_audit_seq(
                profile_id, gate_id, status, tail_s_unlocked, evidence_summary, detail,
                verified_wall_s, verified_subject_id, hardware_key, image_version, policy_rev,
                expires_wall_s, evidence_hash, source
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                record.profile_id,
                record.gate_id,
                record.status.as_str(),
                tail,
                record.evidence_summary,
                record.detail,
                record.verified_wall_s,
                record.verified_subject_id,
                record.hardware_key,
                record.image_version,
                record.policy_rev,
                record.expires_wall_s,
                record.evidence_hash,
                record.source.as_str(),
            ],
        )?;
        let seq = tx.last_insert_rowid();
        append_audit_event(
            &tx,
            record.verified_wall_s,
            if record.status == GateStatus::Fail {
                "CRITICAL"
            } else {
                "INFO"
            },
            &format!(
                "Account {} gate {} -> {} (#seq {seq}, {}): {}",
                record.profile_id,
                record.gate_id,
                record.status.as_str(),
                record.source.as_str(),
                record.evidence_summary
            ),
        )?;
        tx.commit()?;
        Ok(seq)
    }

    /// True if the newest trusted result of this partition is a current pass.
    ///
    /// Mirrors `ultra_gates::is_evidence_current`: G1 and G11 are bound to a hardware key and G4
    /// to an image version. Rows without a trusted source are ignored.
    #[allow(clippy::too_many_arguments)]
    pub fn is_gate_current_v6(
        &self,
        profile_id: &str,
        gate_id: &str,
        expected_subject_id: &str,
        expected_hardware_key: Option<&str>,
        expected_image_version: Option<&str>,
        current_policy_rev: u32,
        now_wall_s: i64,
    ) -> Result<bool, StoreError> {
        let required = |value: Option<&str>| value.filter(|v| !v.is_empty()).map(str::to_string);
        let (hardware, image) = match gate_id {
            "G1" | "G11" => match required(expected_hardware_key) {
                Some(key) => (Some(key), None),
                None => return Ok(false),
            },
            "G4" => match required(expected_image_version) {
                Some(version) => (None, Some(version)),
                None => return Ok(false),
            },
            "G2" | "G3" | "G5" | "G6" | "G7" | "G8" | "G9" | "G10" | "G12" => (None, None),
            _ => return Ok(false),
        };
        if expected_subject_id.is_empty() {
            return Ok(false);
        }
        let latest = self
            .conn
            .prepare_cached(
                "SELECT status, policy_rev, expires_wall_s, COALESCE(evidence_hash, '')
                 FROM account_gate_audit_seq
                 WHERE profile_id = ?1 AND gate_id = ?2 AND verified_subject_id = ?3
                   AND source IN ('DAEMON_INTERNAL', 'CALIBRATION_EXECUTOR')
                   AND (?4 IS NULL OR hardware_key = ?4)
                   AND (?5 IS NULL OR image_version = ?5)
                 ORDER BY seq DESC LIMIT 1",
            )?
            .query_row(
                params![profile_id, gate_id, expected_subject_id, hardware, image],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        Ok(latest.is_some_and(|(status, policy_rev, expires, hash)| {
            status == GateStatus::Pass.as_str()
                && policy_rev == i64::from(current_policy_rev)
                && !expires.is_some_and(|at| now_wall_s >= at)
                && !hash.is_empty()
        }))
    }
}

#[cfg(test)]
mod tests;
