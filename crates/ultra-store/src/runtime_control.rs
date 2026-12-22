//! Release 2.0 ledger operations (schema v6): verified Colab readings, monthly settlement, the
//! hardware catalogue, one-time approvals, provider operations and partitioned gate evidence.
//!
//! Every write is one `BEGIN IMMEDIATE` transaction. The connection keeps `synchronous = FULL`.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use ultra_contract::{ApprovalKind, ColabCheck, GateStatus, ProviderOperationState};
use ultra_domain::{
    AdmissionBlockReason, AdmissionPolicy, CalibrationApprovalSpec, CapScope, HardwareCatalogEntry,
    HardwareSpecKey, LaneKind, LeaseBurnEstimate, LeaseState, MilliCu, RuntimeAdmissionDecision,
    RuntimeAdmissionInput, RuntimeLeaseSummary, Seconds, SettlementAttribution, SleepPolicy,
    WorkloadProfile, attribute_monthly_settlement, can_transition_to_voided, evaluate_calibration,
    evaluate_runtime_admission, verified_rev21_plan,
};

use crate::monitor::{insert_colab_check_in, validate_colab_check};
use crate::{LedgerWriter, NewOutboxEffect, StoreError, append_audit_event, enqueue_effect};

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

/// SHA-256 over the parts of one piece of gate evidence. Each part is length-prefixed, so that
/// two different lists cannot give the same hash.
pub fn evidence_hash(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.len().to_le_bytes());
        hasher.update(part.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// A successful account reading that passed every check of
/// [`LedgerWriter::latest_verified_colab_reading`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedColabReading {
    pub balance_mcu: MilliCu,
    pub rate_mcu_h: MilliCu,
    pub active_assignments: u32,
    pub checked_wall_s: i64,
    /// The names of the runtimes that the same check listed. `None` when the list was not read.
    /// Missing is not empty.
    pub listed_runtimes: Option<Vec<String>>,
}

impl VerifiedColabReading {
    /// `None` when the runtime list was not read. Missing is not zero.
    pub fn runtimes_listed_count(&self) -> Option<u32> {
        self.listed_runtimes
            .as_ref()
            .map(|list| u32::try_from(list.len()).unwrap_or(u32::MAX))
    }

    /// True if this check itself listed the runtime with exactly this name. False without a
    /// list, so a rate is never given to a runtime that the check did not show.
    pub fn lists(&self, runtime_name: &str) -> bool {
        self.listed_runtimes
            .as_ref()
            .is_some_and(|list| list.iter().any(|name| name == runtime_name))
    }

    /// True if this check listed a runtime with another name, so its use was not all from
    /// `runtime_name`.
    pub fn lists_another(&self, runtime_name: &str) -> bool {
        self.listed_runtimes
            .as_ref()
            .is_some_and(|list| list.iter().any(|name| name != runtime_name))
    }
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

/// The removals of one verified subject that a settlement must wait for. The release of each
/// lease of a window starts its own cooldown, which the `leases` table enforces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubjectRemovals {
    /// A runtime is being stopped, or one that appeared again is not deleted yet.
    pub pending: bool,
    /// The newest confirmed removal of a runtime that had appeared again.
    pub latest_reappeared_removal_wall_s: Option<i64>,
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

fn verified_reading_in(
    conn: &Connection,
    profile_id: &str,
    expected_subject_id: &str,
    now_wall_s: i64,
    max_age_s: u64,
) -> Result<Option<VerifiedColabReading>, StoreError> {
    // Take the newest row first, then judge it. A filter on `success` would bring back an older
    // reading.
    let row = conn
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
    verified_reading_from(&payload, expected_subject_id, checked_wall_s)
}

/// The reading of one stored check, if the check itself has no issue and names the subject.
pub(crate) fn verified_reading_from(
    payload: &str,
    expected_subject_id: &str,
    checked_wall_s: i64,
) -> Result<Option<VerifiedColabReading>, StoreError> {
    let check: ColabCheck = serde_json::from_str(payload)?;
    if check.issue.is_some() || check.account_id.as_deref() != Some(expected_subject_id) {
        return Ok(None);
    }
    let listed_runtimes = check
        .inventory
        .runtimes
        .map(|list| list.into_iter().map(|runtime| runtime.name).collect());
    Ok(check.reading.map(|reading| VerifiedColabReading {
        balance_mcu: reading.balance_mcu,
        rate_mcu_h: reading.rate_mcu_h,
        active_assignments: reading.active_assignments,
        checked_wall_s,
        listed_runtimes,
    }))
}

/// How old a successful reading can be and still count against the global rate cap.
const GLOBAL_RATE_READING_MAX_AGE_S: i64 = 900;

/// The newest successful reading of a profile inside [`GLOBAL_RATE_READING_MAX_AGE_S`]. A failed
/// check after it proves nothing about the runtimes, so it does not remove their burn.
fn recent_successful_reading_in(
    conn: &Connection,
    profile_id: &str,
    expected_subject_id: &str,
    now_wall_s: i64,
) -> Result<Option<VerifiedColabReading>, StoreError> {
    let mut statement = conn.prepare_cached(
        "SELECT checked_wall_s, payload FROM colab_checks
         WHERE profile_id = ?1 AND account_id = ?2 AND success = 1
           AND checked_wall_s >= ?3 AND checked_wall_s <= ?4
         ORDER BY checked_wall_s DESC, seq DESC",
    )?;
    let mut rows = statement.query(params![
        profile_id,
        expected_subject_id,
        now_wall_s.saturating_sub(GLOBAL_RATE_READING_MAX_AGE_S),
        now_wall_s
    ])?;
    while let Some(row) = rows.next()? {
        let payload: String = row.get(1)?;
        if let Some(reading) = verified_reading_from(&payload, expected_subject_id, row.get(0)?)? {
            return Ok(Some(reading));
        }
    }
    Ok(None)
}

/// The live rate that admission judges when one cap holds for all accounts.
///
/// The domain rule counts each active lease by its planned rate. It adds the live rate, less the
/// planned rates of the requester's own active leases. So the burn that no active lease explains
/// is summed here over each enabled Google account. Without such burn, the requester's own rate
/// stays. The rate of the requester's account is never below `own_rate`.
fn combined_live_rate_in(
    conn: &Connection,
    leases: &[RuntimeLeaseSummary],
    subject: Option<&str>,
    own_rate: MilliCu,
    now_wall_s: i64,
) -> Result<MilliCu, StoreError> {
    let planned = |account: &str| {
        leases
            .iter()
            .filter(|lease| {
                lease.state == LeaseState::Active
                    && lease.verified_subject_id.as_deref() == Some(account)
            })
            .fold(0_i64, |sum, lease| {
                sum.saturating_add(lease.rate_max_mcu_h.0.max(0))
            })
    };
    // Two profiles can be signed into one Google account. Count it one time: the newest reading
    // wins, and of two readings of one second the higher rate.
    let mut newest: HashMap<String, (i64, i64)> = HashMap::new();
    let mut statement = conn.prepare_cached(
        "SELECT profile_id, verified_subject_id FROM accounts
         WHERE enabled = 1 AND verified_subject_id IS NOT NULL
         ORDER BY profile_id",
    )?;
    let accounts =
        statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in accounts {
        let (profile, account) = row?;
        let Some(reading) = recent_successful_reading_in(conn, &profile, &account, now_wall_s)?
        else {
            continue;
        };
        let seen = (reading.checked_wall_s, reading.rate_mcu_h.0);
        let kept = newest.entry(account).or_insert(seen);
        *kept = (*kept).max(seen);
    }
    let mut rates: HashMap<String, i64> = newest
        .into_iter()
        .map(|(account, (_, rate))| (account, rate))
        .collect();
    if let Some(subject) = subject {
        let rate = rates.entry(subject.to_string()).or_insert(0);
        *rate = (*rate).max(own_rate.0);
    }
    let unplanned = rates.iter().fold(0_i64, |sum, (account, rate)| {
        sum.saturating_add(rate.saturating_sub(planned(account)).max(0))
    });
    if unplanned == 0 {
        return Ok(own_rate);
    }
    Ok(MilliCu(
        unplanned.saturating_add(subject.map_or(0, planned)),
    ))
}

fn reliability_in(
    conn: &Connection,
    profile_id: &str,
    expected_subject_id: &str,
    now_wall_s: i64,
    window_s: u64,
) -> Result<CheckReliability, StoreError> {
    let since = now_wall_s.saturating_sub(i64::try_from(window_s).unwrap_or(i64::MAX));
    let (checks, successes): (i64, i64) = conn.query_row(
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

fn owner_remaining_in(
    conn: &Connection,
    owner_id: &str,
    budget_period: &str,
) -> Result<MilliCu, StoreError> {
    require_period(budget_period)?;
    let limit: i64 = conn
        .query_row(
            "SELECT colab_limit_mcu FROM owner_budgets WHERE owner_id = ?1",
            params![owner_id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| StoreError::OwnerNotFound(owner_id.to_string()))?;
    let booked: i64 = conn.query_row(
        "SELECT COALESCE(SUM(settled_mcu + unresolved_mcu), 0) FROM owner_monthly_usage
         WHERE owner_id = ?1 AND budget_period = ?2",
        params![owner_id, budget_period],
        |r| r.get(0),
    )?;
    let open = open_reserved_mcu_in(conn, owner_id)?;
    Ok(MilliCu(
        limit.saturating_sub(booked).saturating_sub(open).max(0),
    ))
}

/// The part of each open reservation of a project that no settlement row books yet.
fn open_reserved_mcu_in(conn: &Connection, owner_id: &str) -> Result<i64, StoreError> {
    Ok(conn.query_row(
        "SELECT COALESCE(SUM(MAX(
                l.reserved_mcu - COALESCE(s.settled_mcu + s.unresolved_mcu, 0), 0)), 0)
         FROM leases l LEFT JOIN settlements s ON s.lease_id = l.lease_id
         WHERE l.owner_id = ?1 AND l.state NOT IN ('RELEASED','VOIDED')",
        params![owner_id],
        |r| r.get(0),
    )?)
}

fn subject_early_remaining_in(
    conn: &Connection,
    verified_subject_id: &str,
    budget_period: &str,
) -> Result<MilliCu, StoreError> {
    require_hex64(verified_subject_id, "verified subject")?;
    require_period(budget_period)?;
    let used: i64 = conn.query_row(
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

/// Append one partitioned gate result inside the transaction of its caller.
fn insert_gate_evidence_in(
    tx: &Transaction<'_>,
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
        tx,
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
    Ok(seq)
}

/// G1: the time from the stop request to the confirmed removal of a runtime. The caller records
/// it in the transaction that releases the lease, so a restart cannot lose a failure.
///
/// An accepted delete gives a pass or a failure. Without one there is no pass, and a failure
/// needs more than 900 s and a delete that the provider did not answer with `404`.
fn record_teardown_in(
    tx: &Transaction<'_>,
    lease: &RuntimeLeaseRecord,
    confirmed_wall_s: i64,
) -> Result<(), StoreError> {
    let (Some(requested), Some(_), Some(subject)) = (
        lease.stop_requested_wall_s,
        &lease.runtime_id,
        &lease.verified_subject_id,
    ) else {
        return Ok(());
    };
    let (accepted, refused): (bool, bool) = tx.query_row(
        "SELECT
            EXISTS(SELECT 1 FROM provider_operations WHERE lease_id = ?1
                   AND op_kind = 'DELETE' AND state IN ('ACCEPTED','SUCCEEDED')),
            EXISTS(SELECT 1 FROM provider_operations WHERE lease_id = ?1
                   AND op_kind = 'DELETE' AND state = 'FAILED'
                   AND COALESCE(http_status, 0) <> 404)",
        params![lease.lease_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let teardown_s = confirmed_wall_s.saturating_sub(requested);
    let slow = teardown_s > G1_MAX_TEARDOWN_S;
    if !accepted && !(slow && refused) {
        return Ok(());
    }
    let status = if slow {
        GateStatus::Fail
    } else {
        GateStatus::Pass
    };
    let summary = format!("runtime teardown confirmed in {teardown_s}s");
    let image = lease.image_version.as_deref();
    let hash = evidence_hash(&[
        "G1",
        status.as_str(),
        subject,
        &lease.hardware_key,
        image.unwrap_or(""),
        &lease.lease_id,
        &summary,
    ]);
    insert_gate_evidence_in(
        tx,
        &GateEvidenceRecord {
            profile_id: &lease.profile_id,
            gate_id: "G1",
            status,
            tail_s_unlocked: None,
            evidence_summary: &summary,
            detail: &lease_gate_detail(&lease.lease_id),
            verified_wall_s: confirmed_wall_s,
            verified_subject_id: subject,
            hardware_key: Some(&lease.hardware_key),
            image_version: image,
            policy_rev: GATE_POLICY_REV,
            expires_wall_s: Some(confirmed_wall_s.saturating_add(G1_VALID_S)),
            evidence_hash: &hash,
            source: if lease.workload == WorkloadProfile::Calibration {
                TrustedGateSource::CalibrationExecutor
            } else {
                TrustedGateSource::DaemonInternal
            },
        },
    )?;
    Ok(())
}

fn removals_in(
    conn: &Connection,
    verified_subject_id: &str,
) -> Result<SubjectRemovals, StoreError> {
    Ok(conn.query_row(
        "SELECT
            EXISTS(SELECT 1 FROM runtimes
                   WHERE verified_subject_id = ?1 AND state = 'STOPPING')
            OR EXISTS(SELECT 1 FROM effect_outbox e JOIN leases l ON l.lease_id = e.lease_id
                      WHERE l.verified_subject_id = ?1 AND e.status <> 'ACKED'
                        AND json_extract(e.payload_json, '$.reappeared')),
            (SELECT MAX(r.last_absent_check_wall_s) FROM runtimes r
             WHERE r.verified_subject_id = ?1 AND r.state = 'REMOVAL_CONFIRMED'
               AND EXISTS(SELECT 1 FROM effect_outbox e
                          WHERE e.lease_id = r.lease_id
                            AND json_extract(e.payload_json, '$.reappeared')))",
        params![verified_subject_id],
        |r| {
            Ok(SubjectRemovals {
                pending: r.get(0)?,
                latest_reappeared_removal_wall_s: r.get(1)?,
            })
        },
    )?)
}

#[allow(clippy::too_many_arguments)]
fn gate_current_in(
    conn: &Connection,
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
    let latest = conn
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
        verified_reading_in(
            &self.conn,
            profile_id,
            expected_subject_id,
            now_wall_s,
            max_age_s,
        )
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
        reliability_in(
            &self.conn,
            profile_id,
            expected_subject_id,
            now_wall_s,
            window_s,
        )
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
        self.settle_window(window, false)
    }

    /// [`Self::settle_monthly_window`], and in the same transaction move each lease of the
    /// window from `SETTLING` to `RELEASED`.
    pub fn settle_window_and_release(
        &mut self,
        window: &SettlementWindow,
    ) -> Result<SettlementOutcome, StoreError> {
        self.settle_window(window, true)
    }

    fn settle_window(
        &mut self,
        window: &SettlementWindow,
        release_leases: bool,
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

        if release_leases {
            // A runtime that is there again still uses the balance that this window reads.
            let removals = removals_in(&tx, &window.verified_subject_id)?;
            if removals.pending {
                return Err(StoreError::Domain(
                    "a runtime of this account is still being removed".into(),
                ));
            }
            if removals
                .latest_reappeared_removal_wall_s
                .is_some_and(|at| window.wall_s < at.saturating_add(SETTLEMENT_COOLDOWN_S))
            {
                return Err(StoreError::Domain(
                    "the cooldown of a removed runtime did not end".into(),
                ));
            }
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

        if release_leases {
            for estimate in &window.leases {
                tx.execute(
                    "UPDATE leases SET state = 'SETTLING'
                     WHERE lease_id = ?1 AND state = 'RELEASE_CONFIRMED'",
                    params![estimate.lease_id],
                )?;
                // The table CHECK refuses a release before the 1,200 s cooldown ends.
                tx.execute(
                    "UPDATE leases SET state = 'RELEASED', settled_wall_s = ?2
                     WHERE lease_id = ?1 AND state = 'SETTLING'",
                    params![estimate.lease_id, window.wall_s],
                )?;
            }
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
        owner_remaining_in(&self.conn, owner_id, budget_period)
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
        subject_early_remaining_in(&self.conn, verified_subject_id, budget_period)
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
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seq = insert_gate_evidence_in(&tx, record)?;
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
        gate_current_in(
            &self.conn,
            profile_id,
            gate_id,
            expected_subject_id,
            expected_hardware_key,
            expected_image_version,
            current_policy_rev,
            now_wall_s,
        )
    }
}

// ---------------------------------------------------------------------------
// Release 2.0 runtime orchestration: admission, provider operations, stop, release.
//
// These methods serve both ledger kinds. Each one is the only path that the daemon has to change
// a lease on a production ledger, so each one checks its own evidence.
// ---------------------------------------------------------------------------

/// Longest active time of a calibration run (decision D2).
pub const CALIBRATION_MAX_TTL_S: u64 = 1_200;
/// Largest reservation of a calibration run (decision D2).
pub const CALIBRATION_MAX_RESERVATION_MCU: i64 = 33_000;
/// Time without a sighting after the last create attempt, before absence can be confirmed.
pub const OPERATOR_QUIET_PERIOD_S: i64 = 180;
/// Consecutive failed stop attempts that raise the persistent alert.
pub const STOP_ALERT_FAILURES: u32 = 3;
/// Revision of the gate rules that new evidence is recorded under.
pub const GATE_POLICY_REV: u32 = 1;
/// How long a teardown result counts.
pub const G1_VALID_S: i64 = 30 * 86_400;
/// The slowest teardown that passes G1.
const G1_MAX_TEARDOWN_S: i64 = 900;

const RELIABILITY_WINDOW_S: u64 = 3_600;
/// The shortest cooldown before a release can settle. The `leases` table enforces the same.
const SETTLEMENT_COOLDOWN_S: i64 = 1_200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditSeverity {
    Info,
    Warn,
    Critical,
}

impl AuditSeverity {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Critical => "CRITICAL",
        }
    }
}

/// One request for a runtime lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeAdmissionRequest {
    pub idempotency_key: String,
    pub lease_id: String,
    pub profile_id: String,
    pub owner_id: String,
    pub hardware_key: String,
    pub workload: WorkloadProfile,
    pub sleep_policy: SleepPolicy,
    pub ttl_s: Seconds,
    pub tail_s: Option<Seconds>,
    pub job_label: String,
    /// Required. A production lease consumes it here; a calibration consumes it later.
    pub approval_id: Option<String>,
    /// Calibration only: the hash of the program that would run.
    pub diagnostic_sha256: Option<String>,
    pub replacing_lease_id: Option<String>,
    pub now_wall_s: i64,
    pub now_monotonic_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeAdmissionOutcome {
    /// `None` when the request was refused.
    pub lease_id: Option<String>,
    pub decision: RuntimeAdmissionDecision,
}

/// The newest create request of a lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateOperation {
    pub request_id: String,
    pub runtime_id: String,
    pub operation_name: Option<String>,
    pub state: ProviderOperationState,
    pub definite_non_creating_refusal: bool,
    /// The accepted operation ended without capacity, so it made nothing.
    pub confirmed_no_capacity: bool,
    pub http_status: Option<u16>,
    pub created_wall_s: i64,
    /// Time of the last send of this request, or of its last answer.
    pub updated_wall_s: i64,
}

/// One lease with the evidence that the daemon acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeLeaseRecord {
    pub lease_id: String,
    pub profile_id: String,
    pub owner_id: String,
    pub lane: String,
    pub accelerator: String,
    pub state: LeaseState,
    pub rate_max_mcu_h: MilliCu,
    pub reserved_mcu: MilliCu,
    pub ttl_s: Seconds,
    pub tail_s: Seconds,
    pub created_wall_s: i64,
    pub release_confirmed_wall_s: Option<i64>,
    pub job_label: String,
    pub verified_subject_id: Option<String>,
    pub hardware_key: String,
    pub workload: WorkloadProfile,
    pub sleep_policy: SleepPolicy,
    pub deadline_wall_s: Option<i64>,
    pub deadline_monotonic_ns: Option<u64>,
    pub stop_requested_wall_s: Option<i64>,
    pub approval_id: Option<String>,
    /// Set only after the provider showed the runtime.
    pub runtime_id: Option<String>,
    pub image_version: Option<String>,
    pub quarantined: bool,
    /// The runtime showed another image than the one that passed G4, and no new G4 passed yet.
    pub image_changed: bool,
    /// The Mac slept or restarted, and the runtime is not in use again yet.
    pub slept: bool,
    pub create: Option<CreateOperation>,
    pub runtime_first_seen_wall_s: Option<i64>,
    pub absent_confirmations: u32,
    pub last_absent_check_wall_s: Option<i64>,
}

impl RuntimeLeaseRecord {
    /// `runtimes/{id}` of the runtime that the create request names.
    pub fn runtime_name(&self) -> Option<String> {
        self.create
            .as_ref()
            .map(|create| format!("runtimes/{}", create.runtime_id))
    }

    /// A create request left the Mac and no sighting or refusal settled it. A late create can
    /// still produce a runtime, so absence alone does not release the lease.
    pub fn create_unresolved(&self) -> bool {
        self.runtime_id.is_none()
            && self.create.as_ref().is_some_and(|create| {
                matches!(
                    create.state,
                    ProviderOperationState::Sent
                        | ProviderOperationState::Accepted
                        | ProviderOperationState::Ambiguous
                )
            })
    }

    /// The quiet period passed and the absence was seen twice, the second time after it.
    pub fn ready_for_absent_confirmation(&self, now_wall_s: i64) -> bool {
        self.create_unresolved()
            && self.create.as_ref().is_some_and(|create| {
                let quiet_end = create.updated_wall_s + OPERATOR_QUIET_PERIOD_S;
                create.state == ProviderOperationState::Ambiguous
                    && now_wall_s >= quiet_end
                    && self.absent_confirmations >= 2
                    && self
                        .last_absent_check_wall_s
                        .is_some_and(|at| at >= quiet_end)
            })
    }
}

/// Either clock can end a lease: the wall clock holds over a reboot, and the continuous clock
/// holds when the wall clock is set back. The same rule as `ultra_engine::deadline_passed`.
fn deadline_passed(lease: &RuntimeLeaseRecord, wall_s: i64, monotonic_ns: u64) -> bool {
    lease.deadline_wall_s.is_some_and(|at| wall_s >= at)
        || lease
            .deadline_monotonic_ns
            .is_some_and(|at| monotonic_ns >= at)
}

/// The `detail` of gate evidence that one lease produced.
pub fn lease_gate_detail(lease_id: &str) -> String {
    format!("lease {lease_id}")
}

/// What the daemon learned from the direct answer to a create request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateResolution {
    /// The provider took the request, or already holds a runtime with this ID.
    Accepted { operation_name: Option<String> },
    /// No answer proves that nothing was created, and none proves that something was.
    Ambiguous { http_status: Option<u16> },
    /// The create operation ended without capacity, and the runtime is absent. Nothing was
    /// made, so a calibration approval stays usable. The lease releases through the stop path.
    NoCapacity,
}

/// What a create transition allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateSend {
    /// The record is durable. Send the request now.
    Send {
        /// [`LedgerWriter::current_removal_seq`] of the same transaction, so the caller has
        /// nothing to wait for between its last deadline check and the request.
        removal_seq: i64,
    },
    /// The lease passed its deadline. Nothing may go out.
    PastDeadline,
}

/// A runtime as the provider showed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedRuntime {
    pub runtime_id: String,
    pub hardware_key: String,
    pub image_version: Option<String>,
    pub wall_s: i64,
    /// [`LedgerWriter::current_removal_seq`] from before the request that showed the runtime.
    pub read_removal_seq: i64,
}

/// What one successful account read shows beside its balance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileReconcile {
    pub verified_subject_id: String,
    /// Lowercase SHA-256 hex digest of the verified OpenID email, when available.
    pub verified_email_hash: Option<String>,
    /// The complete runtime specification list. `None` if the provider did not give it.
    pub specs: Option<Vec<(HardwareSpecKey, bool)>>,
    /// Runtime ID and hardware key of each listed runtime.
    pub runtimes: Vec<(String, String)>,
    /// [`LedgerWriter::current_removal_seq`] from before the inventory was asked for.
    pub read_removal_seq: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbsentCheck {
    pub confirmations: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StopRecord {
    /// Every lease that the stop applies to.
    pub affected: Vec<String>,
    /// The subset that never had a runtime and is now `VOIDED`.
    pub voided: Vec<String>,
    pub outbox_ids: Vec<i64>,
}

/// One queued stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopEffect {
    pub outbox_id: i64,
    pub lease_id: String,
    pub effect_kind: String,
    pub status: String,
    pub attempts: u32,
    pub consecutive_failures: u32,
    pub created_wall_s: i64,
    /// The runtime of a released lease appeared again. The lease keeps its state.
    pub reappeared: bool,
}

/// Evidence that a release confirmation rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseEvidence {
    /// The direct read found nothing and the complete inventory omits the name.
    VerifiedAbsent,
}

/// One approval as the ledger holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRecord {
    pub approval_id: String,
    pub kind: ApprovalKind,
    pub profile_id: String,
    pub verified_subject_id: String,
    pub owner_id: String,
    pub hardware_key: String,
    pub workload: WorkloadProfile,
    pub sleep_policy: SleepPolicy,
    pub diagnostic_sha256: Option<String>,
    pub max_ttl_s: Seconds,
    pub max_reservation_mcu: MilliCu,
    pub expires_wall_s: i64,
    pub consumed_by_lease_id: Option<String>,
    pub revoked_wall_s: Option<i64>,
}

/// The receipt key of an admission and the hash of what it asks for. The lease ID and the time
/// are not part of the command: a repeat has new ones.
fn admission_receipt(
    request: &RuntimeAdmissionRequest,
    workload: &str,
) -> Result<(String, String), StoreError> {
    let command = serde_json::to_string(&(
        &request.profile_id,
        &request.owner_id,
        &request.hardware_key,
        workload,
        sleep_policy_str(request.sleep_policy),
        request.ttl_s,
        request.tail_s,
        &request.job_label,
        &request.approval_id,
        &request.diagnostic_sha256,
    ))?;
    Ok((
        format!("admit:{}", request.idempotency_key),
        hex::encode(Sha256::digest(command.as_bytes())),
    ))
}

fn admission_replay_in(
    conn: &Connection,
    key: &str,
    command_sha256: &str,
) -> Result<Option<RuntimeAdmissionOutcome>, StoreError> {
    let replay: Option<(String, String)> = conn
        .query_row(
            "SELECT command_sha256, response_json FROM idempotency_keys
             WHERE idempotency_key = ?1",
            params![key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((sha, response)) = replay else {
        return Ok(None);
    };
    if sha != command_sha256 {
        return Err(StoreError::IdempotencyConflict(key.to_string()));
    }
    let (lease_id, decision): (String, RuntimeAdmissionDecision) = serde_json::from_str(&response)?;
    Ok(Some(RuntimeAdmissionOutcome {
        lease_id: Some(lease_id),
        decision,
    }))
}

fn removal_seq_in(conn: &Connection) -> Result<i64, StoreError> {
    Ok(conn.query_row(
        "SELECT removal_seq FROM ledger_state WHERE id = 1",
        [],
        |r| r.get(0),
    )?)
}

/// What a stop records in its own transaction, beside the stop itself.
enum StopNote<'a> {
    Plain,
    GateFailure(&'a GateEvidenceRecord<'a>),
    /// Evidence that the ledger did not take, so a person must reconcile.
    Unreconciled(&'a str),
}

const STOP_EFFECT_KINDS: &str = "('UNASSIGN_RUNTIME', 'EMERGENCY_KILL', 'STOP_RUNTIME')";

fn workload_from_str(text: &str) -> Result<WorkloadProfile, StoreError> {
    Ok(match text {
        "INTERACTIVE_COMPUTE" => WorkloadProfile::InteractiveCompute,
        "SUPERVISED_EXECUTION" => WorkloadProfile::SupervisedExecution,
        "UNATTENDED_EXECUTION" => WorkloadProfile::UnattendedExecution,
        "EXTERNAL_STORAGE" => WorkloadProfile::ExternalStorage,
        "AGENT_EXECUTION" => WorkloadProfile::AgentExecution,
        "CALIBRATION" => WorkloadProfile::Calibration,
        other => return Err(StoreError::Domain(format!("unknown workload {other}"))),
    })
}

fn sleep_policy_from_str(text: &str) -> Result<SleepPolicy, StoreError> {
    match text {
        "STOP_ON_SLEEP" => Ok(SleepPolicy::StopOnSleep),
        "KEEP_RUNNING" => Ok(SleepPolicy::KeepRunning),
        other => Err(StoreError::Domain(format!("unknown sleep policy {other}"))),
    }
}

fn op_state_from_str(text: &str) -> Result<ProviderOperationState, StoreError> {
    use ProviderOperationState as S;
    [
        S::Intent,
        S::Sent,
        S::Accepted,
        S::Succeeded,
        S::Failed,
        S::Ambiguous,
    ]
    .into_iter()
    .find(|state| op_state_str(*state) == text)
    .ok_or_else(|| StoreError::Domain(format!("unknown operation state {text}")))
}

struct RawLease {
    record: RuntimeLeaseRecord,
    state: String,
    workload: String,
    sleep_policy: String,
    create_state: Option<String>,
}

/// Leases that are not terminal, or one lease by ID in any state.
pub(crate) fn read_runtime_leases(
    conn: &Connection,
    lease_id: Option<&str>,
) -> Result<Vec<RuntimeLeaseRecord>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT l.lease_id, l.profile_id, l.owner_id, l.lane, l.accelerator, l.state,
                l.rate_max_mcu_h, l.reserved_mcu, l.ttl_s, l.tail_s, l.created_wall_s,
                l.release_confirmed_wall_s, l.job_label, l.verified_subject_id, l.hardware_key,
                l.workload_profile, l.sleep_policy, l.deadline_wall_s, l.deadline_monotonic_ns,
                l.stop_requested_wall_s, l.approval_id, l.runtime_id, l.image_version,
                l.quarantined, c.request_id, c.runtime_id, c.operation_name, c.state,
                c.definite_non_creating_refusal, c.http_status, c.created_wall_s,
                c.updated_wall_s, r.first_seen_wall_s, r.absent_confirmations,
                r.last_absent_check_wall_s, c.no_capacity, l.image_changed_wall_s IS NOT NULL,
                l.sleep_reconcile_wall_s IS NOT NULL
         FROM leases l
         LEFT JOIN provider_operations c ON c.op_id = (
             SELECT MAX(op_id) FROM provider_operations
             WHERE lease_id = l.lease_id AND op_kind = 'CREATE')
         LEFT JOIN runtimes r ON r.runtime_id = c.runtime_id
         WHERE CASE WHEN ?1 IS NULL THEN l.state NOT IN ('RELEASED','VOIDED')
                    ELSE l.lease_id = ?1 END
         ORDER BY l.profile_id, l.lane, l.created_wall_s, l.lease_id",
    )?;
    let rows = stmt.query_map(params![lease_id], |r| {
        let request_id: Option<String> = r.get(24)?;
        let create = match request_id {
            Some(request_id) => Some(CreateOperation {
                request_id,
                runtime_id: r.get(25)?,
                operation_name: r.get(26)?,
                state: ProviderOperationState::Intent,
                definite_non_creating_refusal: r.get(28)?,
                confirmed_no_capacity: r.get(35)?,
                http_status: r.get(29)?,
                created_wall_s: r.get(30)?,
                updated_wall_s: r.get(31)?,
            }),
            None => None,
        };
        Ok(RawLease {
            state: r.get(5)?,
            workload: r.get(15)?,
            sleep_policy: r.get(16)?,
            create_state: r.get(27)?,
            record: RuntimeLeaseRecord {
                lease_id: r.get(0)?,
                profile_id: r.get(1)?,
                owner_id: r.get(2)?,
                lane: r.get(3)?,
                accelerator: r.get(4)?,
                state: LeaseState::Unknown,
                rate_max_mcu_h: MilliCu(r.get(6)?),
                reserved_mcu: MilliCu(r.get(7)?),
                ttl_s: Seconds(r.get::<_, i64>(8)?.max(0) as u64),
                tail_s: Seconds(r.get::<_, i64>(9)?.max(0) as u64),
                created_wall_s: r.get(10)?,
                release_confirmed_wall_s: r.get(11)?,
                job_label: r.get(12)?,
                verified_subject_id: r.get(13)?,
                hardware_key: r.get(14)?,
                workload: WorkloadProfile::InteractiveCompute,
                sleep_policy: SleepPolicy::StopOnSleep,
                deadline_wall_s: r.get(17)?,
                deadline_monotonic_ns: r.get::<_, Option<i64>>(18)?.map(|v| v.max(0) as u64),
                stop_requested_wall_s: r.get(19)?,
                approval_id: r.get(20)?,
                runtime_id: r.get(21)?,
                image_version: r.get(22)?,
                quarantined: r.get(23)?,
                image_changed: r.get(36)?,
                slept: r.get(37)?,
                create,
                runtime_first_seen_wall_s: r.get(32)?,
                absent_confirmations: r.get::<_, Option<u32>>(33)?.unwrap_or(0),
                last_absent_check_wall_s: r.get(34)?,
            },
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        let raw = row?;
        let mut record = raw.record;
        record.state = LeaseState::parse(&raw.state)
            .ok_or_else(|| StoreError::Domain(format!("invalid state: {}", raw.state)))?;
        record.workload = workload_from_str(&raw.workload)?;
        record.sleep_policy = sleep_policy_from_str(&raw.sleep_policy)?;
        if let (Some(create), Some(state)) = (record.create.as_mut(), raw.create_state) {
            create.state = op_state_from_str(&state)?;
        }
        out.push(record);
    }
    Ok(out)
}

fn lease_in(conn: &Connection, lease_id: &str) -> Result<RuntimeLeaseRecord, StoreError> {
    read_runtime_leases(conn, Some(lease_id))?
        .pop()
        .ok_or_else(|| StoreError::LeaseNotFound(lease_id.to_string()))
}

/// The provider confirmed that the runtime of this lease is gone, or that none was made.
fn release_is_confirmed(state: LeaseState) -> bool {
    matches!(
        state,
        LeaseState::ReleaseConfirmed
            | LeaseState::Settling
            | LeaseState::Released
            | LeaseState::Voided
    )
}

/// Count one confirmed removal and stamp the lease and its runtimes with it.
fn stamp_removal_in(tx: &Transaction<'_>, lease_id: &str) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE ledger_state SET removal_seq = removal_seq + 1 WHERE id = 1",
        [],
    )?;
    for table in ["leases", "runtimes"] {
        tx.execute(
            &format!(
                "UPDATE {table}
                 SET last_removal_seq = (SELECT removal_seq FROM ledger_state WHERE id = 1)
                 WHERE lease_id = ?1"
            ),
            params![lease_id],
        )?;
    }
    Ok(())
}

/// A runtime that an ended lease asked for is there again. Show it as `STOPPING` and queue one
/// delete for this appearance. A delete that still waits serves the same appearance.
#[allow(clippy::too_many_arguments)]
fn queue_reappeared_delete_in(
    tx: &Transaction<'_>,
    lease_id: &str,
    profile_id: &str,
    verified_subject_id: &str,
    runtime_id: &str,
    hardware_key: &str,
    wall_s: i64,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO runtimes(
            runtime_id, lease_id, profile_id, verified_subject_id, provider_name,
            hardware_key, state, first_seen_wall_s, last_seen_wall_s
         ) VALUES (?1, ?2, ?3, ?4, 'runtimes/' || ?1, ?5, 'STOPPING', ?6, ?6)
         ON CONFLICT(runtime_id) DO UPDATE SET state = 'STOPPING',
            last_seen_wall_s = excluded.last_seen_wall_s,
            absent_confirmations = 0, last_absent_check_wall_s = NULL",
        params![
            runtime_id,
            lease_id,
            profile_id,
            verified_subject_id,
            hardware_key,
            wall_s
        ],
    )?;
    let (waiting, appearance): (bool, i64) = tx.query_row(
        "SELECT COALESCE(SUM(status <> 'ACKED'), 0) > 0, COUNT(*) + 1 FROM effect_outbox
         WHERE lease_id = ?1 AND json_extract(payload_json, '$.reappeared')",
        params![lease_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if waiting {
        return Ok(());
    }
    // Each appearance needs its own delete, also two in the same second.
    enqueue_effect(
        tx,
        NewOutboxEffect {
            idempotency_key: &format!("reappeared:{runtime_id}:{appearance}"),
            lease_id,
            effect_kind: "EMERGENCY_KILL",
            payload_json: &serde_json::json!({
                "lease_id": lease_id,
                "reason": "a removed runtime appeared again",
                "reappeared": true,
                "consecutive_failures": 0,
            })
            .to_string(),
            wall_s,
        },
    )?;
    append_audit_event(
        tx,
        wall_s,
        "CRITICAL",
        &format!("Lease {lease_id}: its removed runtime appeared again; delete queued"),
    )?;
    Ok(())
}

/// [`LedgerWriter::record_unowned_runtime`] inside the transaction of its caller.
fn record_unowned_runtime_in(
    tx: &Transaction<'_>,
    profile_id: &str,
    verified_subject_id: &str,
    runtime_id: &str,
    hardware_key: &str,
    read_removal_seq: i64,
    wall_s: i64,
) -> Result<bool, StoreError> {
    // A voided lease, or one whose create found no capacity, can have no runtime row yet.
    let removed: Option<String> = tx
        .query_row(
            "SELECT l.lease_id FROM provider_operations c
             JOIN leases l ON l.lease_id = c.lease_id
             LEFT JOIN runtimes r ON r.runtime_id = c.runtime_id
             WHERE c.runtime_id = ?1 AND c.op_kind = 'CREATE'
               AND l.profile_id = ?2 AND l.verified_subject_id = ?3
               AND l.state IN ('RELEASE_CONFIRMED','SETTLING','RELEASED','VOIDED')
               AND COALESCE(r.state, 'REMOVAL_CONFIRMED') = 'REMOVAL_CONFIRMED'
               AND COALESCE(r.last_removal_seq, l.last_removal_seq, 0) <= ?4",
            params![
                runtime_id,
                profile_id,
                verified_subject_id,
                read_removal_seq
            ],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(lease_id) = &removed {
        queue_reappeared_delete_in(
            tx,
            lease_id,
            profile_id,
            verified_subject_id,
            runtime_id,
            hardware_key,
            wall_s,
        )?;
    }
    let owned: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM provider_operations WHERE runtime_id = ?1)",
        params![runtime_id],
        |r| r.get(0),
    )?;
    if !owned {
        let inserted = tx.execute(
            "INSERT INTO runtimes(
                runtime_id, profile_id, verified_subject_id, provider_name, hardware_key,
                state, first_seen_wall_s, last_seen_wall_s
             ) VALUES (?1, ?2, ?3, 'runtimes/' || ?1, ?4, 'UNOWNED_EXTERNAL', ?5, ?5)
             ON CONFLICT(runtime_id) DO UPDATE SET last_seen_wall_s = excluded.last_seen_wall_s
             ON CONFLICT(provider_name) DO NOTHING",
            params![
                runtime_id,
                profile_id,
                verified_subject_id,
                hardware_key,
                wall_s
            ],
        )?;
        if inserted > 0 {
            tx.execute(
                "UPDATE runtimes SET state = 'UNOWNED_EXTERNAL' WHERE runtime_id = ?1",
                params![runtime_id],
            )?;
        }
    }
    Ok(removed.is_some())
}

/// True only if a read of this Google account through this profile said that it can start the
/// hardware. An account without such an answer can start nothing: the shared catalogue row says
/// what another account can start.
fn account_can_start_in(
    conn: &Connection,
    profile_id: &str,
    verified_subject_id: &str,
    hardware_key: &str,
) -> Result<bool, StoreError> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM account_hardware_eligibility
         WHERE profile_id = ?1 AND verified_subject_id = ?2 AND hardware_key = ?3
           AND eligible = 1)",
        params![profile_id, verified_subject_id, hardware_key],
        |r| r.get(0),
    )?)
}

fn upsert_account_eligibility_in(
    tx: &Transaction<'_>,
    profile_id: &str,
    verified_subject_id: &str,
    specs: &[(HardwareSpecKey, bool)],
    wall_s: i64,
) -> Result<(), StoreError> {
    require_hex64(verified_subject_id, "verified subject")?;
    let account_row = "INSERT INTO account_hardware_eligibility(
            profile_id, verified_subject_id, hardware_key, eligible, updated_wall_s
        ) VALUES (?1, ?2, ?3, ?4, ?5)
        ON CONFLICT(profile_id, verified_subject_id, hardware_key) DO UPDATE SET
            eligible = excluded.eligible, updated_wall_s = excluded.updated_wall_s";
    let listed: Vec<String> = specs.iter().map(|(key, _)| key.canonical_key()).collect();
    for ((spec, eligible), key) in specs.iter().zip(&listed) {
        if HardwareSpecKey::parse_canonical(key).as_ref() != Some(spec) {
            continue;
        }
        tx.execute(
            "INSERT INTO hardware_catalog(
                hardware_key, variant, accelerator, shape, lane, updated_wall_s
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(hardware_key) DO UPDATE SET updated_wall_s = excluded.updated_wall_s",
            params![
                key,
                spec.variant,
                spec.accelerator,
                spec.shape,
                spec.infer_lane().map(LaneKind::as_str),
                wall_s,
            ],
        )?;
        tx.execute(
            account_row,
            params![profile_id, verified_subject_id, key, eligible, wall_s],
        )?;
    }
    let known: Vec<String> = {
        let mut stmt = tx.prepare_cached("SELECT hardware_key FROM hardware_catalog")?;
        stmt.query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    for key in known.iter().filter(|key| !listed.contains(key)) {
        tx.execute(
            account_row,
            params![profile_id, verified_subject_id, key, false, wall_s],
        )?;
    }
    // The catalogue row is eligible while one account in use can start it. A disabled account, or
    // an earlier Google account of a profile, does not count.
    const ANY_ACCOUNT: &str = "EXISTS(
        SELECT 1 FROM account_hardware_eligibility e
         WHERE e.hardware_key = hardware_catalog.hardware_key AND e.eligible = 1
           AND NOT EXISTS(SELECT 1 FROM accounts a WHERE a.profile_id = e.profile_id
                AND (a.enabled = 0 OR COALESCE(a.verified_subject_id, e.verified_subject_id)
                                      <> e.verified_subject_id)))";
    tx.execute(
        &format!(
            "UPDATE hardware_catalog SET
                eligible = {ANY_ACCOUNT},
                allocatable = {ANY_ACCOUNT} AND lane IS NOT NULL
                    AND calibrated_rate_mcu_h IS NOT NULL AND rate_observed_wall_s IS NOT NULL"
        ),
        [],
    )?;
    Ok(())
}

/// Queued stops that are not acknowledged.
pub(crate) fn stop_effects_in(conn: &Connection) -> Result<Vec<StopEffect>, StoreError> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT outbox_id, lease_id, effect_kind, status, attempts, payload_json, created_wall_s
         FROM effect_outbox
         WHERE effect_kind IN {STOP_EFFECT_KINDS} AND status <> 'ACKED'
         ORDER BY outbox_id ASC"
    ))?;
    let rows = stmt.query_map([], |r| {
        let payload: String = r.get(5)?;
        let payload = serde_json::from_str::<serde_json::Value>(&payload).unwrap_or_default();
        let consecutive_failures = payload["consecutive_failures"]
            .as_u64()
            .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX));
        Ok(StopEffect {
            outbox_id: r.get(0)?,
            lease_id: r.get(1)?,
            effect_kind: r.get(2)?,
            status: r.get(3)?,
            attempts: r.get::<_, i64>(4)?.clamp(0, i64::from(u32::MAX)) as u32,
            consecutive_failures,
            created_wall_s: r.get(6)?,
            reappeared: payload["reappeared"].as_bool().unwrap_or(false),
        })
    })?;
    rows.collect::<Result<_, _>>().map_err(StoreError::from)
}

fn approval_in(conn: &Connection, approval_id: &str) -> Result<Option<ApprovalRecord>, StoreError> {
    let row = conn
        .query_row(
            "SELECT kind, profile_id, verified_subject_id, owner_id, hardware_key,
                    workload_profile, sleep_policy, diagnostic_sha256, max_ttl_s,
                    max_reservation_mcu, expires_wall_s, consumed_by_lease_id, revoked_wall_s
             FROM approvals WHERE approval_id = ?1",
            params![approval_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    ApprovalRecord {
                        approval_id: approval_id.to_string(),
                        kind: ApprovalKind::Runtime,
                        profile_id: r.get(1)?,
                        verified_subject_id: r.get(2)?,
                        owner_id: r.get(3)?,
                        hardware_key: r.get(4)?,
                        workload: WorkloadProfile::InteractiveCompute,
                        sleep_policy: SleepPolicy::StopOnSleep,
                        diagnostic_sha256: r.get(7)?,
                        max_ttl_s: Seconds(r.get::<_, i64>(8)?.max(0) as u64),
                        max_reservation_mcu: MilliCu(r.get(9)?),
                        expires_wall_s: r.get(10)?,
                        consumed_by_lease_id: r.get(11)?,
                        revoked_wall_s: r.get(12)?,
                    },
                ))
            },
        )
        .optional()?;
    row.map(|(kind, workload, sleep, mut record)| {
        record.kind = if kind == "CALIBRATION" {
            ApprovalKind::Calibration
        } else {
            ApprovalKind::Runtime
        };
        record.workload = workload_from_str(&workload)?;
        record.sleep_policy = sleep_policy_from_str(&sleep)?;
        Ok(record)
    })
    .transpose()
}

/// Consume the calibration approval of a lease, if it has one that is still open. A runtime can
/// exist from here on, so the person must approve again for a new run.
fn consume_calibration_in(
    tx: &Transaction<'_>,
    lease_id: &str,
    wall_s: i64,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE approvals SET consumed_by_lease_id = ?1, consumed_wall_s = ?2
         WHERE approval_id = (SELECT approval_id FROM leases WHERE lease_id = ?1)
           AND kind = 'CALIBRATION'
           AND consumed_by_lease_id IS NULL AND revoked_wall_s IS NULL",
        params![lease_id, wall_s],
    )?;
    Ok(())
}

/// The run of this lease never started, so the person must approve a new one.
fn revoke_unused_calibration_in(
    tx: &Transaction<'_>,
    lease_id: &str,
    wall_s: i64,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE approvals SET revoked_wall_s = ?2
         WHERE approval_id = (SELECT approval_id FROM leases WHERE lease_id = ?1)
           AND kind = 'CALIBRATION'
           AND consumed_by_lease_id IS NULL AND revoked_wall_s IS NULL",
        params![lease_id, wall_s],
    )?;
    Ok(())
}

/// Start the settlement cooldown of an account again from `wall_s`.
fn cooldown_start_in(
    tx: &Transaction<'_>,
    profile_id: &str,
    wall_s: i64,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE account_ledger_state
         SET last_release_confirmed_wall_s = MAX(COALESCE(last_release_confirmed_wall_s, 0), ?2)
         WHERE profile_id = ?1",
        params![profile_id, wall_s],
    )?;
    if profile_id == ultra_contract::DEFAULT_PROFILE_ID {
        tx.execute(
            "UPDATE ledger_state
             SET last_release_confirmed_wall_s = MAX(COALESCE(last_release_confirmed_wall_s, 0), ?1)
             WHERE id = 1",
            params![wall_s],
        )?;
    }
    Ok(())
}

fn ack_effects_in(
    tx: &Transaction<'_>,
    lease_id: &str,
    kinds: &str,
    wall_s: i64,
) -> Result<(), StoreError> {
    tx.execute(
        &format!(
            "UPDATE effect_outbox SET status = 'ACKED', updated_wall_s = ?2
             WHERE lease_id = ?1 AND effect_kind IN {kinds} AND status <> 'ACKED'"
        ),
        params![lease_id, wall_s],
    )?;
    Ok(())
}

/// Close a lease that an upgrade quarantined, after a person checked that nothing runs for it.
///
/// With a verified subject it settles like each release. Without one no balance change can be
/// attributed to it, so it is released here. Its release time plus the cooldown is the earliest
/// settle time that the `leases` table accepts.
fn close_quarantined_in(
    tx: &Transaction<'_>,
    lease: &RuntimeLeaseRecord,
    wall_s: i64,
) -> Result<(), StoreError> {
    let lease_id = lease.lease_id.as_str();
    match lease.state {
        // The release time of these is written already, and it cannot change.
        LeaseState::ReleaseConfirmed | LeaseState::Settling => {
            tx.execute(
                "UPDATE leases SET state = 'SETTLING' WHERE lease_id = ?1",
                params![lease_id],
            )?;
            cooldown_start_in(tx, &lease.profile_id, wall_s)?;
            ack_effects_in(
                tx,
                lease_id,
                "('START_RUNTIME', 'RECONCILE_RUNTIME')",
                wall_s,
            )?;
            ack_effects_in(tx, lease_id, STOP_EFFECT_KINDS, wall_s)?;
        }
        _ => release_in(tx, lease_id, wall_s)?,
    }
    if lease.verified_subject_id.is_none() {
        tx.execute(
            "UPDATE leases SET state = 'RELEASED',
                    settled_wall_s = MAX(?2, release_confirmed_wall_s + ?3)
             WHERE lease_id = ?1",
            params![lease_id, wall_s, SETTLEMENT_COOLDOWN_S],
        )?;
    }
    Ok(())
}

/// `RELEASE_CONFIRMED` then `SETTLING`, with the cooldown start of the account.
fn release_in(tx: &Transaction<'_>, lease_id: &str, wall_s: i64) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE leases SET state = 'RELEASE_CONFIRMED',
                release_confirmed_wall_s = MAX(?2, created_wall_s)
         WHERE lease_id = ?1",
        params![lease_id, wall_s],
    )?;
    tx.execute(
        "UPDATE leases SET state = 'SETTLING' WHERE lease_id = ?1",
        params![lease_id],
    )?;
    let profile_id: String = tx.query_row(
        "SELECT profile_id FROM leases WHERE lease_id = ?1",
        params![lease_id],
        |r| r.get(0),
    )?;
    cooldown_start_in(tx, &profile_id, wall_s)?;
    ack_effects_in(
        tx,
        lease_id,
        "('START_RUNTIME', 'RECONCILE_RUNTIME')",
        wall_s,
    )?;
    ack_effects_in(tx, lease_id, STOP_EFFECT_KINDS, wall_s)
}

impl LedgerWriter {
    pub fn runtime_leases(&self) -> Result<Vec<RuntimeLeaseRecord>, StoreError> {
        read_runtime_leases(&self.conn, None)
    }

    pub fn runtime_lease(&self, lease_id: &str) -> Result<RuntimeLeaseRecord, StoreError> {
        lease_in(&self.conn, lease_id)
    }

    pub fn pending_stop_effects(&self) -> Result<Vec<StopEffect>, StoreError> {
        stop_effects_in(&self.conn)
    }

    pub fn approval_record(&self, approval_id: &str) -> Result<Option<ApprovalRecord>, StoreError> {
        approval_in(&self.conn, approval_id)
    }

    /// The removals of one verified subject that a settlement must wait for.
    pub fn subject_removals(
        &self,
        verified_subject_id: &str,
    ) -> Result<SubjectRemovals, StoreError> {
        removals_in(&self.conn, verified_subject_id)
    }

    /// True if this lease itself produced a failure of this gate.
    pub fn lease_failed_gate(&self, lease_id: &str, gate_id: &str) -> Result<bool, StoreError> {
        self.lease_has_gate_row(lease_id, gate_id, GateStatus::Fail)
    }

    /// True if this lease itself produced a pass of this gate. The pass can be expired.
    pub fn lease_passed_gate(&self, lease_id: &str, gate_id: &str) -> Result<bool, StoreError> {
        self.lease_has_gate_row(lease_id, gate_id, GateStatus::Pass)
    }

    fn lease_has_gate_row(
        &self,
        lease_id: &str,
        gate_id: &str,
        status: GateStatus,
    ) -> Result<bool, StoreError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM account_gate_audit_seq
             WHERE gate_id = ?1 AND detail = ?2 AND status = ?3
               AND source IN ('DAEMON_INTERNAL', 'CALIBRATION_EXECUTOR'))",
            params![gate_id, lease_gate_detail(lease_id), status.as_str()],
            |r| r.get(0),
        )?)
    }

    /// True if this lease itself passed G4 with this image, and that pass is still current. A
    /// pass of another lease with the same image does not count.
    pub fn lease_passed_g4(
        &self,
        lease_id: &str,
        image_version: &str,
        now_wall_s: i64,
    ) -> Result<bool, StoreError> {
        let lease = lease_in(&self.conn, lease_id)?;
        let Some(subject) = &lease.verified_subject_id else {
            return Ok(false);
        };
        let own: Option<String> = self
            .conn
            .query_row(
                "SELECT status FROM account_gate_audit_seq
                 WHERE profile_id = ?1 AND gate_id = 'G4' AND detail = ?2 AND image_version = ?3
                   AND source IN ('DAEMON_INTERNAL', 'CALIBRATION_EXECUTOR')
                 ORDER BY seq DESC LIMIT 1",
                params![lease.profile_id, lease_gate_detail(lease_id), image_version],
                |r| r.get(0),
            )
            .optional()?;
        Ok(own.as_deref() == Some(GateStatus::Pass.as_str())
            && gate_current_in(
                &self.conn,
                &lease.profile_id,
                "G4",
                subject,
                Some(&lease.hardware_key),
                Some(image_version),
                GATE_POLICY_REV,
                now_wall_s,
            )?)
    }

    /// Record the nonce of an accepted approval proof. False if the ledger already holds it.
    ///
    /// A row stays for ever. A rule that removed old rows by the wall clock would open a used
    /// proof again after the clock jumps ahead and is then corrected.
    pub fn consume_human_nonce(
        &mut self,
        nonce: &str,
        wall_s: i64,
        ttl_s: u64,
    ) -> Result<bool, StoreError> {
        if nonce.is_empty() || wall_s < 0 {
            return Err(StoreError::Domain("invalid approval nonce".into()));
        }
        let ttl = i64::try_from(ttl_s).unwrap_or(i64::MAX);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO human_auth_nonces(nonce, expires_wall_s, consumed_wall_s)
             VALUES (?1, ?2, ?3)",
            params![nonce, wall_s.saturating_add(ttl), wall_s],
        )?;
        tx.commit()?;
        Ok(inserted == 1)
    }

    /// Append one audit event on its own.
    pub fn record_audit(
        &mut self,
        severity: AuditSeverity,
        summary: &str,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        append_audit_event(&tx, wall_s, severity.as_str(), summary)?;
        tx.commit()?;
        Ok(())
    }

    /// Evaluate a runtime request against the live ledger and, on success, hold its reservation
    /// and queue its start, all in one transaction.
    /// The answer of an earlier admission with the key of this request, if the ledger holds
    /// one. The same key with another command is refused.
    pub fn replayed_admission(
        &self,
        request: &RuntimeAdmissionRequest,
    ) -> Result<Option<RuntimeAdmissionOutcome>, StoreError> {
        let (key, command_sha256) = admission_receipt(request, workload_str(request.workload)?)?;
        admission_replay_in(&self.conn, &key, &command_sha256)
    }

    pub fn admit_runtime_lease(
        &mut self,
        policy: &AdmissionPolicy,
        request: &RuntimeAdmissionRequest,
    ) -> Result<RuntimeAdmissionOutcome, StoreError> {
        let spec = HardwareSpecKey::parse_canonical(&request.hardware_key).ok_or_else(|| {
            StoreError::Domain(format!("invalid hardware key: {}", request.hardware_key))
        })?;
        let workload = workload_str(request.workload)?;
        let calibration = request.workload == WorkloadProfile::Calibration;
        if request.idempotency_key.is_empty() || request.lease_id.is_empty() {
            return Err(StoreError::Domain(
                "a lease request needs an idempotency key and a lease ID".into(),
            ));
        }
        let ttl = i64::try_from(request.ttl_s.0)
            .map_err(|_| StoreError::Domain("lease TTL is out of range".into()))?;
        let now = request.now_wall_s;
        let (key, command_sha256) = admission_receipt(request, workload)?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(outcome) = admission_replay_in(&tx, &key, &command_sha256)? {
            return Ok(outcome);
        }

        let (enabled, subject): (bool, Option<String>) = tx
            .query_row(
                "SELECT enabled, verified_subject_id FROM accounts WHERE profile_id = ?1",
                params![request.profile_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| {
                StoreError::Domain(format!("Unknown account profile: {}", request.profile_id))
            })?;
        if !enabled {
            return Err(StoreError::Domain(format!(
                "account {} is disabled",
                request.profile_id
            )));
        }
        let subject_text = subject.clone().unwrap_or_default();

        let (global_reconciliation, cap_scope): (bool, String) = tx.query_row(
            "SELECT reconciliation_pending, cap_scope FROM ledger_state WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let (expiring, tranche_age, unsettled, account_reconciliation, last_release): (
            i64,
            i64,
            i64,
            bool,
            Option<i64>,
        ) = tx.query_row(
            "SELECT expiring_tranche_mcu, oldest_tranche_age_days,
                    unsettled_delayed_charges_mcu, reconciliation_pending,
                    last_release_confirmed_wall_s
             FROM account_ledger_state WHERE profile_id = ?1",
            params![request.profile_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;

        // Use that no balance reading shows yet still leaves the account: each open hold of the
        // subject stays in the floor proof.
        let held: i64 = tx.query_row(
            "SELECT COALESCE(SUM(unresolved_mcu), 0) FROM settlements
             WHERE verified_subject_id = ?1 AND resolved_wall_s IS NULL",
            params![subject_text],
            |r| r.get(0),
        )?;
        let unsettled = unsettled.saturating_add(held);

        let reading = verified_reading_in(
            &tx,
            &request.profile_id,
            &subject_text,
            now,
            policy.max_balance_age_s.0,
        )?;
        let reliability = reliability_in(
            &tx,
            &request.profile_id,
            &subject_text,
            now,
            RELIABILITY_WINDOW_S,
        )?;
        let reliable = reliability.successes >= 1
            && u64::from(reliability.successes) * 5 >= u64::from(reliability.checks) * 4;

        let catalog: Option<(bool, Option<i64>)> = tx
            .query_row(
                "SELECT allocatable, calibrated_rate_mcu_h FROM hardware_catalog
                 WHERE hardware_key = ?1",
                params![request.hardware_key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let account_can_start = account_can_start_in(
            &tx,
            &request.profile_id,
            &subject_text,
            &request.hardware_key,
        )?;
        let reservation_rate = match catalog {
            // A calibration reserves the whole cap, because its rate is not known.
            Some(_) if calibration && account_can_start => policy.max_combined_rate_mcu_h,
            Some((true, Some(rate))) if !calibration && account_can_start => MilliCu(rate),
            _ => MilliCu::ZERO,
        };

        let mut leases = Vec::new();
        for lease in read_runtime_leases(&tx, None)? {
            let lane = LaneKind::parse(&lease.lane)
                .ok_or_else(|| StoreError::Domain(format!("invalid lane: {}", lease.lane)))?;
            let hardware_key =
                HardwareSpecKey::parse_canonical(&lease.hardware_key).ok_or_else(|| {
                    StoreError::Domain(format!("invalid hardware key: {}", lease.hardware_key))
                })?;
            leases.push(RuntimeLeaseSummary {
                lease_id: lease.lease_id,
                verified_subject_id: lease.verified_subject_id,
                lane,
                hardware_key,
                state: lease.state,
                rate_max_mcu_h: lease.rate_max_mcu_h,
                reserved_mcu: lease.reserved_mcu,
                release_confirmed_wall_s: lease.release_confirmed_wall_s,
            });
        }

        let gate = |gate_id: &str| {
            gate_current_in(
                &tx,
                &request.profile_id,
                gate_id,
                &subject_text,
                Some(&request.hardware_key),
                None,
                GATE_POLICY_REV,
                now,
            )
        };
        let gates_g1_g3_passed = gate("G1")? && gate("G2")? && gate("G3")?;
        let mut workload_gates_current = true;
        for gate_id in request.workload.pre_create_gates() {
            workload_gates_current &= gate(gate_id)?;
        }
        // A storage job that outlives one signed credential also needs the G6 renewal proof.
        if request.workload == WorkloadProfile::ExternalStorage && request.ttl_s.0 > 3_600 {
            workload_gates_current &= gate("G6")?;
        }

        let approval = match &request.approval_id {
            Some(id) => Some(
                approval_in(&tx, id)?
                    .ok_or_else(|| StoreError::Domain(format!("unknown approval {id}")))?,
            ),
            None => None,
        };
        let open_approval = approval
            .as_ref()
            .filter(|a| a.consumed_by_lease_id.is_none() && a.revoked_wall_s.is_none());
        let calibration_approval = open_approval
            .filter(|a| a.kind == ApprovalKind::Calibration)
            .filter(|a| {
                a.profile_id == request.profile_id && a.sleep_policy == request.sleep_policy
            })
            .and_then(|a| {
                Some(CalibrationApprovalSpec {
                    approval_id: a.approval_id.clone(),
                    verified_subject_id: a.verified_subject_id.clone(),
                    owner_id: a.owner_id.clone(),
                    hardware_key: HardwareSpecKey::parse_canonical(&a.hardware_key)?,
                    diagnostic_sha256: a.diagnostic_sha256.clone()?,
                    max_ttl_s: a.max_ttl_s,
                    max_reservation_mcu: a.max_reservation_mcu,
                    expires_wall_s: a.expires_wall_s,
                })
            });

        let cap_scope = if cap_scope == "PER_VERIFIED_SUBJECT" {
            CapScope::PerVerifiedSubject
        } else {
            CapScope::Global
        };
        let own_rate = reading.as_ref().map_or(MilliCu::ZERO, |r| r.rate_mcu_h);
        let live_rate = if cap_scope == CapScope::Global {
            combined_live_rate_in(&tx, &leases, subject.as_deref(), own_rate, now)?
        } else {
            own_rate
        };

        let period = budget_period_utc(now);
        let subject_remaining = match &subject {
            Some(subject) => subject_early_remaining_in(&tx, subject, &period)?,
            None => MilliCu::ZERO,
        };
        let input = RuntimeAdmissionInput {
            now_wall_s: now,
            observed_balance_mcu: reading.as_ref().map_or(MilliCu::ZERO, |r| r.balance_mcu),
            balance_observed_wall_s: reading.as_ref().map_or(0, |r| r.checked_wall_s),
            expiring_tranche_mcu: MilliCu(expiring),
            oldest_fifo_tranche_age_days: u16::try_from(tranche_age).unwrap_or(u16::MAX),
            unsettled_delayed_charges_mcu: MilliCu(unsettled),
            active_leases: leases,
            last_release_confirmed_wall_s: last_release,
            // A runtime that appeared again burns beside each new one until it is deleted.
            reconciliation_pending: global_reconciliation
                || account_reconciliation
                || stop_effects_in(&tx)?.iter().any(|effect| effect.reappeared),
            cap_scope,
            verified_subject_id: subject.clone(),
            owner_id: request.owner_id.clone(),
            hardware_key: spec.clone(),
            workload: request.workload,
            reservation_rate_mcu_h: reservation_rate,
            proposed_ttl_s: request.ttl_s,
            requested_tail_s: request.tail_s,
            latest_check_succeeded: reading.is_some(),
            runtimes_listed_count: reading.as_ref().and_then(|r| r.runtimes_listed_count()),
            active_assignments: reading.as_ref().map_or(0, |r| r.active_assignments),
            live_rate_mcu_h: live_rate,
            check_reliability_ok: reliable,
            owner_remaining_mcu: owner_remaining_in(&tx, &request.owner_id, &period)?,
            subject_early_remaining_mcu: subject_remaining,
            gates_g1_g3_passed,
            workload_gates_current,
            calibration_approval,
            diagnostic_sha256: request.diagnostic_sha256.clone(),
        };

        let mut decision = if calibration {
            evaluate_calibration(policy, &input)
        } else {
            evaluate_runtime_admission(policy, &input)
        };
        if calibration {
            if request.ttl_s.0 > CALIBRATION_MAX_TTL_S {
                decision
                    .reasons
                    .push(AdmissionBlockReason::CalibrationTtlExceeded {
                        ttl_s: request.ttl_s,
                        max_ttl_s: Seconds(CALIBRATION_MAX_TTL_S),
                    });
            }
            if decision.proposed_reserved_mcu.0 > CALIBRATION_MAX_RESERVATION_MCU {
                decision
                    .reasons
                    .push(AdmissionBlockReason::CalibrationReservationExceeded {
                        needed_mcu: decision.proposed_reserved_mcu,
                        max_mcu: MilliCu(CALIBRATION_MAX_RESERVATION_MCU),
                    });
            }
            // One approval serves one open lease at a time.
            if let Some(id) = &request.approval_id {
                let in_use: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM leases
                     WHERE approval_id = ?1 AND state NOT IN ('RELEASED','VOIDED'))",
                    params![id],
                    |r| r.get(0),
                )?;
                if in_use {
                    decision
                        .reasons
                        .push(AdmissionBlockReason::CalibrationApprovalMismatch {
                            field: "concurrent_use".into(),
                        });
                }
            }
        }
        // A replacement must stop and settle the old lease first.
        if request.replacing_lease_id.is_some() {
            decision
                .reasons
                .push(AdmissionBlockReason::FailoverReplacementUnsupported);
        }
        decision.allowed = decision.reasons.is_empty();

        if !decision.allowed {
            append_audit_event(
                &tx,
                now,
                "WARN",
                &format!(
                    "Admission REJECTED for {} on {} ({}): {:?}",
                    request.owner_id, request.profile_id, request.hardware_key, decision.reasons
                ),
            )?;
            tx.commit()?;
            return Ok(RuntimeAdmissionOutcome {
                lease_id: None,
                decision,
            });
        }

        // A production lease needs the person's approval, bound to exactly these values.
        if !calibration {
            let approval = approval
                .as_ref()
                .ok_or_else(|| StoreError::Domain("a runtime needs a one-time approval".into()))?;
            let mismatches = [
                ("kind", approval.kind != ApprovalKind::Runtime),
                ("consumed_or_revoked", open_approval.is_none()),
                ("expired", now >= approval.expires_wall_s),
                ("profile_id", approval.profile_id != request.profile_id),
                (
                    "verified_subject_id",
                    Some(&approval.verified_subject_id) != subject.as_ref(),
                ),
                ("owner_id", approval.owner_id != request.owner_id),
                (
                    "hardware_key",
                    approval.hardware_key != request.hardware_key,
                ),
                ("workload_profile", approval.workload != request.workload),
                (
                    "sleep_policy",
                    approval.sleep_policy != request.sleep_policy,
                ),
                ("max_ttl_s", request.ttl_s > approval.max_ttl_s),
                (
                    "max_reservation_mcu",
                    decision.proposed_reserved_mcu > approval.max_reservation_mcu,
                ),
            ];
            if let Some((field, _)) = mismatches.iter().find(|(_, wrong)| *wrong) {
                return Err(StoreError::Domain(format!(
                    "the request does not match approval {}: {field}",
                    approval.approval_id
                )));
            }
        }

        let lane = spec
            .infer_lane()
            .ok_or_else(|| StoreError::Domain("hardware has no lane".into()))?;
        // A key that v3 cannot name keeps its whole text, so that v3 never shows it as a known
        // accelerator.
        let accelerator: String = spec.to_accelerator().map_or_else(
            || request.hardware_key.chars().take(64).collect(),
            |known| known.short_name().to_string(),
        );
        let deadline_wall = now.saturating_add(ttl);
        let deadline_monotonic = i64::try_from(
            request
                .now_monotonic_ns
                .saturating_add(request.ttl_s.0.saturating_mul(1_000_000_000)),
        )
        .unwrap_or(i64::MAX);
        tx.execute(
            "INSERT INTO leases(
                lease_id, idempotency_key, owner_id, lane, accelerator, state, rate_max_mcu_h,
                ttl_s, tail_s, reserved_mcu, created_wall_s, job_label, profile_id,
                verified_subject_id, hardware_key, workload_profile, sleep_policy,
                deadline_wall_s, deadline_monotonic_ns, approval_id
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'RESERVED', ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                ?15, ?16, ?17, ?18, ?19)",
            params![
                request.lease_id,
                request.idempotency_key,
                request.owner_id,
                lane.as_str(),
                accelerator,
                reservation_rate.0,
                ttl,
                i64::try_from(decision.effective_tail_s.0).unwrap_or(i64::MAX),
                decision.proposed_reserved_mcu.0,
                now,
                request.job_label,
                request.profile_id,
                subject,
                request.hardware_key,
                workload,
                sleep_policy_str(request.sleep_policy),
                deadline_wall,
                deadline_monotonic,
                request.approval_id,
            ],
        )?;
        if !calibration && let Some(id) = &request.approval_id {
            tx.execute(
                "UPDATE approvals SET consumed_by_lease_id = ?2, consumed_wall_s = ?3
                 WHERE approval_id = ?1",
                params![id, request.lease_id, now],
            )?;
        }
        enqueue_effect(
            &tx,
            NewOutboxEffect {
                idempotency_key: &format!("start:{}", request.lease_id),
                lease_id: &request.lease_id,
                effect_kind: "START_RUNTIME",
                payload_json: &serde_json::json!({
                    "lease_id": request.lease_id,
                    "account_id": request.profile_id,
                    "hardware_key": request.hardware_key,
                    "ttl_s": request.ttl_s.0,
                    "tail_s": decision.effective_tail_s.0,
                })
                .to_string(),
                wall_s: now,
            },
        )?;
        append_audit_event(
            &tx,
            now,
            "INFO",
            &format!(
                "Lease {} RESERVED on {} ({}, {} mCU held)",
                request.lease_id,
                request.profile_id,
                request.hardware_key,
                decision.proposed_reserved_mcu.0
            ),
        )?;
        tx.execute(
            "INSERT INTO idempotency_keys(idempotency_key, command_sha256, response_json, created_wall_s)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                key,
                command_sha256,
                serde_json::to_string(&(&request.lease_id, &decision))?,
                now
            ],
        )?;
        tx.commit()?;
        Ok(RuntimeAdmissionOutcome {
            lease_id: Some(request.lease_id.clone()),
            decision,
        })
    }

    /// Make `SENT` durable before the create request leaves the Mac. The intent must exist. A
    /// stopped lease is refused, and the caller must then send nothing.
    ///
    /// Give a clock sample of now. A lease past its deadline is voided here: its create was
    /// never sent, so no runtime can exist.
    pub fn begin_create_send(
        &mut self,
        lease_id: &str,
        wall_s: i64,
        monotonic_ns: u64,
    ) -> Result<CreateSend, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let lease = lease_in(&tx, lease_id)?;
        let create = lease
            .create
            .as_ref()
            .filter(|c| c.state == ProviderOperationState::Intent)
            .ok_or_else(|| StoreError::Domain("no unsent create for this lease".into()))?;
        if lease.stop_requested_wall_s.is_some()
            || !matches!(lease.state, LeaseState::Reserved | LeaseState::Starting)
        {
            return Err(StoreError::Domain(format!(
                "lease {lease_id} cannot start: {}",
                lease.state.as_str()
            )));
        }
        if deadline_passed(&lease, wall_s, monotonic_ns) {
            tx.execute(
                "UPDATE leases SET state = 'VOIDED',
                        stop_requested_wall_s = COALESCE(stop_requested_wall_s, ?2)
                 WHERE lease_id = ?1",
                params![lease_id, wall_s],
            )?;
            // Nothing was sent, so a calibration approval stays usable, as after each other
            // request that never left the Mac.
            close_unsent_start(&tx, lease_id, wall_s)?;
            append_audit_event(
                &tx,
                wall_s,
                "WARN",
                &format!("Lease {lease_id} -> VOIDED: deadline passed before its create was sent"),
            )?;
            tx.commit()?;
            return Ok(CreateSend::PastDeadline);
        }
        tx.execute(
            "UPDATE provider_operations SET state = 'SENT', updated_wall_s = ?2
             WHERE request_id = ?1",
            params![create.request_id, wall_s],
        )?;
        tx.execute(
            "UPDATE leases SET state = 'STARTING' WHERE lease_id = ?1",
            params![lease_id],
        )?;
        tx.execute(
            "UPDATE effect_outbox SET status = 'DISPATCHED', attempts = attempts + 1,
                    updated_wall_s = ?2
             WHERE lease_id = ?1 AND effect_kind = 'START_RUNTIME' AND status <> 'ACKED'",
            params![lease_id, wall_s],
        )?;
        append_audit_event(
            &tx,
            wall_s,
            "INFO",
            &format!("Lease {lease_id} -> STARTING: create request sent"),
        )?;
        let removal_seq = removal_seq_in(&tx)?;
        tx.commit()?;
        Ok(CreateSend::Send { removal_seq })
    }

    /// Note that an ambiguous create request is about to go out again with the same IDs. The
    /// quiet period and the absence count start over.
    ///
    /// Past the deadline nothing changes: an earlier attempt left the Mac, so the caller must
    /// stop the lease.
    pub fn record_create_retry(
        &mut self,
        lease_id: &str,
        wall_s: i64,
        monotonic_ns: u64,
    ) -> Result<CreateSend, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let lease = lease_in(&tx, lease_id)?;
        let create = lease
            .create
            .as_ref()
            .filter(|c| c.state == ProviderOperationState::Ambiguous)
            .ok_or_else(|| StoreError::Domain("no ambiguous create for this lease".into()))?;
        if lease.stop_requested_wall_s.is_some() {
            return Err(StoreError::Domain(format!(
                "lease {lease_id} is stopped: no create can be sent"
            )));
        }
        if deadline_passed(&lease, wall_s, monotonic_ns) {
            return Ok(CreateSend::PastDeadline);
        }
        tx.execute(
            "UPDATE provider_operations SET updated_wall_s = ?2 WHERE request_id = ?1",
            params![create.request_id, wall_s],
        )?;
        tx.execute(
            "UPDATE runtimes SET absent_confirmations = 0, last_absent_check_wall_s = NULL
             WHERE runtime_id = ?1",
            params![create.runtime_id],
        )?;
        append_audit_event(
            &tx,
            wall_s,
            "WARN",
            &format!("Lease {lease_id}: create request sent again with the same IDs"),
        )?;
        let removal_seq = removal_seq_in(&tx)?;
        tx.commit()?;
        Ok(CreateSend::Send { removal_seq })
    }

    /// Record an answer that does not refuse the create directly. An unknown result uses up a
    /// calibration approval here. An accepted create uses it up only when the runtime is seen,
    /// because its operation can still end without capacity.
    ///
    /// A `SENT` create that a restart finds is recorded as `Ambiguous` through this method.
    pub fn record_create_resolution(
        &mut self,
        lease_id: &str,
        resolution: &CreateResolution,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let lease = lease_in(&tx, lease_id)?;
        let create = lease
            .create
            .as_ref()
            .ok_or_else(|| StoreError::Domain("no create for this lease".into()))?;
        let (state, operation_name, http_status) = match resolution {
            CreateResolution::Accepted { operation_name } => (
                ProviderOperationState::Accepted,
                operation_name.as_deref(),
                None,
            ),
            CreateResolution::Ambiguous { http_status } => {
                (ProviderOperationState::Ambiguous, None, *http_status)
            }
            CreateResolution::NoCapacity => {
                if lease.runtime_id.is_some() {
                    return Err(StoreError::Domain(format!(
                        "lease {lease_id} has a runtime, so its create did not fail"
                    )));
                }
                (ProviderOperationState::Failed, None, None)
            }
        };
        // A sighting can have settled the create first. That evidence is stronger.
        if create.state != ProviderOperationState::Succeeded {
            tx.execute(
                "UPDATE provider_operations SET state = ?2,
                        operation_name = COALESCE(?3, operation_name),
                        http_status = COALESCE(?4, http_status), updated_wall_s = ?5,
                        no_capacity = MAX(no_capacity, ?6)
                 WHERE request_id = ?1",
                params![
                    create.request_id,
                    op_state_str(state),
                    operation_name,
                    http_status,
                    wall_s,
                    matches!(resolution, CreateResolution::NoCapacity)
                ],
            )?;
        }
        if state == ProviderOperationState::Ambiguous {
            consume_calibration_in(&tx, lease_id, wall_s)?;
        }
        ack_effects_in(&tx, lease_id, "('START_RUNTIME')", wall_s)?;
        append_audit_event(
            &tx,
            wall_s,
            if state != ProviderOperationState::Accepted {
                "WARN"
            } else {
                "INFO"
            },
            &format!(
                "Provider CREATE for lease {lease_id} -> {}",
                op_state_str(state)
            ),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The direct answer to the create request proves that nothing was created, or the request
    /// never left the Mac. A calibration approval stays usable.
    ///
    /// The lease is `VOIDED`, unless a stop arrived first. A stopped lease keeps its state and
    /// releases through the stop path. Returns true when the lease is `VOIDED`.
    pub fn record_create_refusal(
        &mut self,
        lease_id: &str,
        http_status: Option<u16>,
        wall_s: i64,
    ) -> Result<bool, StoreError> {
        if let Some(status) = http_status
            && (!(400..500).contains(&status) || matches!(status, 408 | 409))
        {
            return Err(StoreError::Domain(format!(
                "HTTP {status} does not prove that nothing was created"
            )));
        }
        let lease = lease_in(&self.conn, lease_id)?;
        let create = lease
            .create
            .clone()
            .filter(|c| c.state == ProviderOperationState::Sent)
            .ok_or_else(|| {
                StoreError::Domain("only the direct answer to a sent create can refuse it".into())
            })?;
        if let Some(status) = http_status
            && lease.stop_requested_wall_s.is_none()
            && !lease.quarantined
        {
            self.mark_operation_definite_refusal_and_void_lease(
                &create.request_id,
                status,
                wall_s,
            )?;
            return Ok(true);
        }
        // A stopped lease, or a request that never left the Mac.
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE provider_operations SET state = 'FAILED', definite_non_creating_refusal = 1,
                    http_status = ?2, updated_wall_s = ?3
             WHERE request_id = ?1",
            params![create.request_id, http_status, wall_s],
        )?;
        let (sent, refused) = create_evidence(&tx, lease_id)?;
        let void = !lease.quarantined && can_transition_to_voided(lease.state, sent, refused);
        if void {
            tx.execute(
                "UPDATE leases SET state = 'VOIDED' WHERE lease_id = ?1",
                params![lease_id],
            )?;
        }
        ack_effects_in(&tx, lease_id, "('START_RUNTIME')", wall_s)?;
        append_audit_event(
            &tx,
            wall_s,
            "WARN",
            &format!(
                "Lease {lease_id}: create refused ({}){}",
                http_status.map_or_else(|| "not sent".into(), |s| format!("HTTP {s}")),
                if void { " -> VOIDED" } else { "" }
            ),
        )?;
        tx.commit()?;
        Ok(void)
    }

    /// The provider showed the runtime of this lease. Bind it, settle the create and use up a
    /// calibration approval.
    ///
    /// A lease whose release is confirmed keeps its state. A request from before its removal
    /// shows nothing new, and the answer is discarded: the result is then false. A later request
    /// shows that the runtime is there again, so its delete is queued.
    pub fn record_runtime_observed(
        &mut self,
        lease_id: &str,
        observed: &ObservedRuntime,
    ) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let lease = lease_in(&tx, lease_id)?;
        let create = lease
            .create
            .as_ref()
            .filter(|c| c.runtime_id == observed.runtime_id)
            .ok_or_else(|| {
                StoreError::Domain(format!(
                    "runtime {} is not the one that lease {lease_id} asked for",
                    observed.runtime_id
                ))
            })?;
        if create.state == ProviderOperationState::Intent {
            return Err(StoreError::Domain(
                "the create request was never sent".into(),
            ));
        }
        let subject = lease
            .verified_subject_id
            .as_deref()
            .ok_or_else(|| StoreError::Domain("the lease has no verified subject".into()))?;
        if release_is_confirmed(lease.state) {
            let removed_at: i64 = tx.query_row(
                "SELECT COALESCE(
                    (SELECT last_removal_seq FROM runtimes WHERE runtime_id = ?2),
                    (SELECT last_removal_seq FROM leases WHERE lease_id = ?1), 0)",
                params![lease_id, observed.runtime_id],
                |r| r.get(0),
            )?;
            if observed.read_removal_seq < removed_at {
                return Ok(false);
            }
            queue_reappeared_delete_in(
                &tx,
                lease_id,
                &lease.profile_id,
                subject,
                &observed.runtime_id,
                &observed.hardware_key,
                observed.wall_s,
            )?;
            tx.commit()?;
            return Ok(true);
        }
        let stopped = lease.stop_requested_wall_s.is_some();
        let image = observed.image_version.as_deref().filter(|v| !v.is_empty());
        tx.execute(
            "INSERT INTO runtimes(
                runtime_id, lease_id, profile_id, verified_subject_id, provider_name,
                hardware_key, image_version, state, first_seen_wall_s, last_seen_wall_s
             ) VALUES (?1, ?2, ?3, ?4, 'runtimes/' || ?1, ?5, ?6, ?7, ?8, ?8)
             ON CONFLICT(runtime_id) DO UPDATE SET
                lease_id = excluded.lease_id,
                hardware_key = excluded.hardware_key,
                image_version = COALESCE(excluded.image_version, image_version),
                state = excluded.state,
                -- A row that only held absence checks starts its life at the first sighting.
                first_seen_wall_s = CASE WHEN ?9 THEN first_seen_wall_s
                                         ELSE excluded.first_seen_wall_s END,
                last_seen_wall_s = excluded.last_seen_wall_s,
                absent_confirmations = 0,
                last_absent_check_wall_s = NULL",
            params![
                observed.runtime_id,
                lease_id,
                lease.profile_id,
                subject,
                observed.hardware_key,
                image,
                if stopped {
                    "STOPPING"
                } else {
                    "OBSERVED_ACTIVE"
                },
                observed.wall_s,
                lease.runtime_id.is_some(),
            ],
        )?;
        tx.execute(
            "UPDATE leases SET runtime_id = ?2, image_version = COALESCE(?3, image_version)
             WHERE lease_id = ?1",
            params![lease_id, observed.runtime_id, image],
        )?;
        if matches!(
            create.state,
            ProviderOperationState::Sent
                | ProviderOperationState::Accepted
                | ProviderOperationState::Ambiguous
        ) {
            tx.execute(
                "UPDATE provider_operations SET state = 'SUCCEEDED', updated_wall_s = ?2
                 WHERE request_id = ?1",
                params![create.request_id, observed.wall_s],
            )?;
        }
        if lease.state == LeaseState::Reserved && !stopped {
            tx.execute(
                "UPDATE leases SET state = 'STARTING' WHERE lease_id = ?1",
                params![lease_id],
            )?;
        }
        consume_calibration_in(&tx, lease_id, observed.wall_s)?;
        ack_effects_in(&tx, lease_id, "('START_RUNTIME')", observed.wall_s)?;
        if lease.runtime_id.is_none() {
            append_audit_event(
                &tx,
                observed.wall_s,
                "INFO",
                &format!(
                    "Lease {lease_id}: runtime observed ({})",
                    observed.hardware_key
                ),
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// The direct read found no runtime and the complete inventory omits its name.
    pub fn record_runtime_absent_check(
        &mut self,
        lease_id: &str,
        wall_s: i64,
    ) -> Result<AbsentCheck, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let lease = lease_in(&tx, lease_id)?;
        let create = lease
            .create
            .as_ref()
            .filter(|c| c.state != ProviderOperationState::Intent)
            .ok_or_else(|| StoreError::Domain("no sent create for this lease".into()))?;
        let subject = lease
            .verified_subject_id
            .as_deref()
            .ok_or_else(|| StoreError::Domain("the lease has no verified subject".into()))?;
        // A check that ran over the release proves nothing more, and a new `STOPPING` row
        // would have no delete.
        if release_is_confirmed(lease.state) {
            return Ok(AbsentCheck {
                confirmations: lease.absent_confirmations,
            });
        }
        tx.execute(
            "INSERT INTO runtimes(
                runtime_id, lease_id, profile_id, verified_subject_id, provider_name,
                hardware_key, state, first_seen_wall_s, last_seen_wall_s,
                absent_confirmations, last_absent_check_wall_s
             ) VALUES (?1, ?2, ?3, ?4, 'runtimes/' || ?1, ?5, 'STOPPING', ?6, ?6, 1, ?6)
             ON CONFLICT(runtime_id) DO UPDATE SET
                absent_confirmations = absent_confirmations + 1,
                last_absent_check_wall_s = excluded.last_absent_check_wall_s",
            params![
                create.runtime_id,
                lease_id,
                lease.profile_id,
                subject,
                lease.hardware_key,
                wall_s,
            ],
        )?;
        let confirmations: u32 = tx.query_row(
            "SELECT absent_confirmations FROM runtimes WHERE runtime_id = ?1",
            params![create.runtime_id],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(AbsentCheck { confirmations })
    }

    /// The count of confirmed removals. Read it before a provider request, and give it with the
    /// answer: an answer from before a removal cannot bring the removed runtime back.
    pub fn current_removal_seq(&self) -> Result<i64, StoreError> {
        removal_seq_in(&self.conn)
    }

    /// Note a runtime of the account inventory. One that no lease asked for is external.
    ///
    /// A runtime that a lease of this profile and Google account asked for, and that lease has
    /// ended, must not be there. It raises a critical audit event and queues an emergency delete.
    /// This needs an inventory that was asked for after the last removal of the runtime, which
    /// `read_removal_seq` shows: an older list can still name it. Returns true for that case.
    #[allow(clippy::too_many_arguments)]
    pub fn record_unowned_runtime(
        &mut self,
        profile_id: &str,
        verified_subject_id: &str,
        runtime_id: &str,
        hardware_key: &str,
        read_removal_seq: i64,
        wall_s: i64,
    ) -> Result<bool, StoreError> {
        require_hex64(verified_subject_id, "verified subject")?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let reappeared = record_unowned_runtime_in(
            &tx,
            profile_id,
            verified_subject_id,
            runtime_id,
            hardware_key,
            read_removal_seq,
            wall_s,
        )?;
        tx.commit()?;
        Ok(reappeared)
    }

    /// The delete of a runtime that appeared again is confirmed. The lease keeps its state, and
    /// the cooldown of its account starts again.
    pub fn confirm_reappeared_removal(
        &mut self,
        outbox_id: i64,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (lease_id, profile_id): (String, String) = tx.query_row(
            "SELECT l.lease_id, l.profile_id FROM effect_outbox e
             JOIN leases l ON l.lease_id = e.lease_id
             WHERE e.outbox_id = ?1 AND json_extract(e.payload_json, '$.reappeared')",
            params![outbox_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        tx.execute(
            "UPDATE runtimes SET state = 'REMOVAL_CONFIRMED', last_absent_check_wall_s = ?2
             WHERE lease_id = ?1 AND state = 'STOPPING'",
            params![lease_id, wall_s],
        )?;
        stamp_removal_in(&tx, &lease_id)?;
        cooldown_start_in(&tx, &profile_id, wall_s)?;
        tx.execute(
            "UPDATE effect_outbox SET status = 'ACKED', updated_wall_s = ?2 WHERE outbox_id = ?1",
            params![outbox_id, wall_s],
        )?;
        append_audit_event(
            &tx,
            wall_s,
            "WARN",
            &format!("Lease {lease_id}: the runtime that appeared again is removed"),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// `STARTING` or `UNKNOWN` to `ACTIVE`. The stop latch refuses it.
    ///
    /// Give the image version that G4 verified: it is stored in the same transaction.
    pub fn mark_runtime_active(
        &mut self,
        lease_id: &str,
        image_version: Option<&str>,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let lease = lease_in(&tx, lease_id)?;
        if lease.stop_requested_wall_s.is_some()
            || lease.runtime_id.is_none()
            || (lease.slept && lease.sleep_policy == SleepPolicy::StopOnSleep)
            || !matches!(lease.state, LeaseState::Starting | LeaseState::Unknown)
        {
            return Err(StoreError::Domain(format!(
                "lease {lease_id} in state {} cannot become active",
                lease.state.as_str()
            )));
        }
        tx.execute(
            "UPDATE leases SET state = 'ACTIVE', image_version = COALESCE(?2, image_version),
                    image_changed_wall_s = NULL, sleep_reconcile_wall_s = NULL
             WHERE lease_id = ?1",
            params![lease_id, image_version],
        )?;
        tx.execute(
            "UPDATE runtimes SET image_version = COALESCE(?2, image_version) WHERE lease_id = ?1",
            params![lease_id, image_version],
        )?;
        ack_effects_in(&tx, lease_id, "('RECONCILE_RUNTIME')", wall_s)?;
        append_audit_event(&tx, wall_s, "INFO", &format!("Lease {lease_id} -> ACTIVE"))?;
        tx.commit()?;
        Ok(())
    }

    /// The runtime of an active lease shows another image than the one that passed G4. The lease
    /// becomes `UNKNOWN` without an image and its local connections close, so nothing attaches
    /// until a new G4 passes. Returns false if the lease was not active.
    pub fn mark_lease_image_changed(
        &mut self,
        lease_id: &str,
        wall_s: i64,
    ) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let lease = lease_in(&tx, lease_id)?;
        if lease.state != LeaseState::Active || lease.stop_requested_wall_s.is_some() {
            return Ok(false);
        }
        tx.execute(
            "UPDATE leases SET state = 'UNKNOWN', image_version = NULL, image_changed_wall_s = ?2
             WHERE lease_id = ?1",
            params![lease_id, wall_s],
        )?;
        tx.execute(
            "UPDATE runtimes SET image_version = NULL WHERE lease_id = ?1",
            params![lease_id],
        )?;
        tx.execute(
            "UPDATE connections SET disconnected_wall_s = ?2
             WHERE lease_id = ?1 AND disconnected_wall_s IS NULL",
            params![lease_id, wall_s],
        )?;
        append_audit_event(
            &tx,
            wall_s,
            "CRITICAL",
            &format!("Lease {lease_id} -> UNKNOWN: the runtime image changed; G4 must run again"),
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Latch a stop on these leases and queue their deletion, in one transaction.
    ///
    /// A lease whose create request never left the Mac goes to `VOIDED` here. A repeat with the
    /// same key returns the first result.
    pub fn record_stop_selected(
        &mut self,
        idempotency_key: &str,
        lease_ids: &[String],
        reason: &str,
        wall_s: i64,
    ) -> Result<StopRecord, StoreError> {
        self.record_stop(
            idempotency_key,
            lease_ids,
            false,
            reason,
            wall_s,
            StopNote::Plain,
        )
    }

    /// [`Self::record_stop_selected`], with the gate failure that is the reason for the stop, in
    /// one transaction. So no interruption can keep the stop and lose the failure. Give it a key
    /// that only this failure uses: a repeat of a key records nothing.
    ///
    /// A failure that the ledger refuses rolls back the whole stop. The caller must then record
    /// the stop with [`Self::record_stop_needing_reconciliation`].
    pub fn record_stop_with_gate_failure(
        &mut self,
        idempotency_key: &str,
        lease_ids: &[String],
        reason: &str,
        wall_s: i64,
        failure: &GateEvidenceRecord<'_>,
    ) -> Result<StopRecord, StoreError> {
        self.record_stop(
            idempotency_key,
            lease_ids,
            false,
            reason,
            wall_s,
            StopNote::GateFailure(failure),
        )
    }

    /// [`Self::record_stop_selected`] for a stop whose evidence the ledger did not take. In the
    /// same transaction it holds new admissions until a person reconciles, and audits `lost`.
    pub fn record_stop_needing_reconciliation(
        &mut self,
        idempotency_key: &str,
        lease_ids: &[String],
        reason: &str,
        wall_s: i64,
        lost: &str,
    ) -> Result<StopRecord, StoreError> {
        self.record_stop(
            idempotency_key,
            lease_ids,
            false,
            reason,
            wall_s,
            StopNote::Unreconciled(lost),
        )
    }

    /// [`Self::record_stop_selected`] for every lease that is not terminal. `expected_lease_ids`
    /// must equal that set, so that a lease the person did not see is not stopped by surprise.
    pub fn record_stop_all_confirmed(
        &mut self,
        idempotency_key: &str,
        expected_lease_ids: &[String],
        reason: &str,
        wall_s: i64,
    ) -> Result<StopRecord, StoreError> {
        self.record_stop(
            idempotency_key,
            expected_lease_ids,
            true,
            reason,
            wall_s,
            StopNote::Plain,
        )
    }

    fn record_stop(
        &mut self,
        idempotency_key: &str,
        ids: &[String],
        all: bool,
        reason: &str,
        wall_s: i64,
        note: StopNote<'_>,
    ) -> Result<StopRecord, StoreError> {
        let mut targets: Vec<String> = ids.to_vec();
        targets.sort_unstable();
        targets.dedup();
        if targets.is_empty() || idempotency_key.is_empty() {
            return Err(StoreError::Domain("a stop needs a key and a lease".into()));
        }
        let key = format!("stop:{idempotency_key}");
        let command_sha256 = hex::encode(Sha256::digest(serde_json::to_vec(&(all, &targets))?));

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
            return Ok(serde_json::from_str(&response)?);
        }

        let open = read_runtime_leases(&tx, None)?;
        let open_gce_ids = crate::gce::read_open_gce_lease_ids(&tx)?;
        let mut open_ids: Vec<&str> = open.iter().map(|l| l.lease_id.as_str()).collect();
        open_ids.extend(open_gce_ids.iter().map(String::as_str));
        open_ids.sort_unstable();
        let matches = if all {
            open_ids == targets.iter().map(String::as_str).collect::<Vec<_>>()
        } else {
            targets.iter().all(|id| open_ids.contains(&id.as_str()))
        };
        if !matches {
            return Err(StoreError::Domain(
                "Stop targets changed. Review the leases again.".into(),
            ));
        }

        let mut record = StopRecord::default();
        let gce_targets: Vec<String> = targets
            .iter()
            .filter(|id| open_gce_ids.contains(id))
            .cloned()
            .collect();
        if !gce_targets.is_empty() {
            let (gce_aff, gce_out, gce_voided) =
                crate::gce::stop_gce_leases_in_tx(&tx, &gce_targets, reason, wall_s)?;
            record.affected.extend(gce_aff);
            record.outbox_ids.extend(gce_out);
            record.voided.extend(gce_voided);
        }
        for lease in open.iter().filter(|l| targets.contains(&l.lease_id)) {
            // The provider already confirmed the release of these.
            if matches!(
                lease.state,
                LeaseState::ReleaseConfirmed | LeaseState::Settling
            ) {
                continue;
            }
            let lease_id = lease.lease_id.as_str();
            record.affected.push(lease_id.to_string());
            tx.execute(
                "UPDATE leases SET stop_requested_wall_s = COALESCE(stop_requested_wall_s, ?2)
                 WHERE lease_id = ?1",
                params![lease_id, wall_s],
            )?;
            let (sent, refused) = create_evidence(&tx, lease_id)?;
            if !lease.quarantined && can_transition_to_voided(lease.state, sent, refused) {
                tx.execute(
                    "UPDATE leases SET state = 'VOIDED' WHERE lease_id = ?1",
                    params![lease_id],
                )?;
                close_unsent_start(&tx, lease_id, wall_s)?;
                revoke_unused_calibration_in(&tx, lease_id, wall_s)?;
                record.voided.push(lease_id.to_string());
                append_audit_event(
                    &tx,
                    wall_s,
                    "INFO",
                    &format!("Lease {lease_id} -> VOIDED: stopped before its create was sent"),
                )?;
                continue;
            }
            tx.execute(
                "UPDATE leases SET state = 'STOP_REQUESTED'
                 WHERE lease_id = ?1 AND state IN ('RESERVED','STARTING','ACTIVE','UNKNOWN')",
                params![lease_id],
            )?;
            tx.execute(
                "UPDATE runtimes SET state = 'STOPPING'
                 WHERE lease_id = ?1 AND state = 'OBSERVED_ACTIVE'",
                params![lease_id],
            )?;
            let outbox_id = enqueue_effect(
                &tx,
                NewOutboxEffect {
                    idempotency_key: &format!("stop-runtime:{lease_id}"),
                    lease_id,
                    effect_kind: "UNASSIGN_RUNTIME",
                    payload_json: &serde_json::json!({
                        "lease_id": lease_id,
                        "reason": reason,
                        "consecutive_failures": 0,
                    })
                    .to_string(),
                    wall_s,
                },
            )?;
            record.outbox_ids.push(outbox_id);
        }
        match note {
            StopNote::Plain => {}
            StopNote::GateFailure(failure) => {
                insert_gate_evidence_in(&tx, failure)?;
            }
            StopNote::Unreconciled(lost) => {
                tx.execute(
                    "UPDATE ledger_state SET reconciliation_pending = 1 WHERE id = 1",
                    [],
                )?;
                for lease_id in &targets {
                    tx.execute(
                        "UPDATE account_ledger_state SET reconciliation_pending = 1
                         WHERE profile_id = (SELECT profile_id FROM leases WHERE lease_id = ?1)",
                        params![lease_id],
                    )?;
                }
                append_audit_event(&tx, wall_s, "CRITICAL", lost)?;
            }
        }
        append_audit_event(
            &tx,
            wall_s,
            "CRITICAL",
            &format!(
                "Stop recorded for {} lease(s) ({reason}); {} never started",
                record.affected.len(),
                record.voided.len()
            ),
        )?;
        tx.execute(
            "INSERT INTO idempotency_keys(idempotency_key, command_sha256, response_json, created_wall_s)
             VALUES (?1, ?2, ?3, ?4)",
            params![key, command_sha256, serde_json::to_string(&record)?, wall_s],
        )?;
        tx.commit()?;
        Ok(record)
    }

    /// Mark a queued stop as in flight.
    pub fn begin_stop_attempt(&mut self, outbox_id: i64, wall_s: i64) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE effect_outbox SET status = 'DISPATCHED', attempts = attempts + 1,
                    updated_wall_s = ?2
             WHERE outbox_id = ?1 AND status <> 'ACKED'",
            params![outbox_id, wall_s],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Close an attempt that did not release the lease. A failure adds to the alert count; an
    /// attempt that only has to wait resets it.
    pub fn finish_stop_attempt(
        &mut self,
        outbox_id: i64,
        failed: bool,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE effect_outbox SET
                status = CASE WHEN ?2 THEN 'FAILED' ELSE 'DISPATCHED' END,
                payload_json = json_set(payload_json, '$.consecutive_failures',
                    CASE WHEN ?2
                         THEN COALESCE(json_extract(payload_json, '$.consecutive_failures'), 0) + 1
                         ELSE 0 END),
                updated_wall_s = ?3
             WHERE outbox_id = ?1 AND status <> 'ACKED'",
            params![outbox_id, failed, wall_s],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Acknowledge a queued stop whose lease is already released or void.
    pub fn close_stop_effect(&mut self, outbox_id: i64, wall_s: i64) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE effect_outbox SET status = 'ACKED', updated_wall_s = ?2
             WHERE outbox_id = ?1 AND EXISTS(
                 SELECT 1 FROM leases l WHERE l.lease_id = effect_outbox.lease_id
                   AND l.state IN ('RELEASE_CONFIRMED','SETTLING','RELEASED','VOIDED'))",
            params![outbox_id, wall_s],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The runtime of a stopped lease is gone. Acknowledge the stop, mark the runtime removed,
    /// start the settlement cooldown and record the G1 result, in one transaction.
    ///
    /// Absence is refused while a create request can still produce the runtime.
    pub fn ack_stop_outbox_and_confirm_release(
        &mut self,
        outbox_id: i64,
        evidence: ReleaseEvidence,
        wall_s: i64,
    ) -> Result<String, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let lease_id: String = tx
            .query_row(
                &format!(
                    "SELECT lease_id FROM effect_outbox
                     WHERE outbox_id = ?1 AND effect_kind IN {STOP_EFFECT_KINDS}"
                ),
                params![outbox_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| StoreError::Domain(format!("no queued stop {outbox_id}")))?;
        let lease = lease_in(&tx, &lease_id)?;
        if lease.stop_requested_wall_s.is_none() || lease.quarantined {
            return Err(StoreError::Domain(format!(
                "lease {lease_id} has no stop that can confirm a release"
            )));
        }
        if lease.create_unresolved() {
            return Err(StoreError::Domain(format!(
                "lease {lease_id}: a late create can still produce a runtime"
            )));
        }
        if matches!(
            lease.state,
            LeaseState::ReleaseConfirmed
                | LeaseState::Settling
                | LeaseState::Released
                | LeaseState::Voided
        ) {
            ack_effects_in(&tx, &lease_id, STOP_EFFECT_KINDS, wall_s)?;
            tx.commit()?;
            return Ok(lease_id);
        }
        let ReleaseEvidence::VerifiedAbsent = evidence;
        tx.execute(
            "UPDATE runtimes SET state = 'REMOVAL_CONFIRMED', last_absent_check_wall_s = ?2
             WHERE lease_id = ?1",
            params![lease_id, wall_s],
        )?;
        // A refusal or a capacity failure made nothing, so a calibration approval stays usable.
        let nothing_created = lease.runtime_id.is_none()
            && lease
                .create
                .as_ref()
                .is_some_and(|c| c.state == ProviderOperationState::Failed);
        if !nothing_created {
            consume_calibration_in(&tx, &lease_id, wall_s)?;
        }
        stamp_removal_in(&tx, &lease_id)?;
        release_in(&tx, &lease_id, wall_s)?;
        record_teardown_in(&tx, &lease, wall_s)?;
        append_audit_event(
            &tx,
            wall_s,
            "INFO",
            &format!("Lease {lease_id}: removal confirmed; settlement cooldown started"),
        )?;
        tx.commit()?;
        Ok(lease_id)
    }

    /// The person confirms that a create with an unknown result made no runtime. This is also the
    /// way out for a lease that an upgrade quarantined, and then `note` must say what was checked.
    ///
    /// The lease does not become `VOIDED`: it goes through the cooldown and settlement, so that a
    /// charge still shows up. A quarantined lease without a verified subject cannot settle, so it
    /// is released at once. The account cooldown still starts.
    pub fn confirm_ambiguous_absent(
        &mut self,
        lease_id: &str,
        note: &str,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let lease = lease_in(&tx, lease_id)?;
        let quarantined =
            lease.quarantined && !matches!(lease.state, LeaseState::Released | LeaseState::Voided);
        let closed = if quarantined {
            if note.trim().is_empty() {
                return Err(StoreError::Domain(format!(
                    "lease {lease_id}: a quarantined lease needs a note of what you checked"
                )));
            }
            close_quarantined_in(&tx, &lease, wall_s)?;
            "quarantined lease closed by hand"
        } else {
            if !lease.ready_for_absent_confirmation(wall_s) {
                return Err(StoreError::Domain(format!(
                    "lease {lease_id} is not ready: it needs an ambiguous create, \
                     {OPERATOR_QUIET_PERIOD_S} s of quiet and two absence checks"
                )));
            }
            let create = lease
                .create
                .as_ref()
                .ok_or_else(|| StoreError::Domain("no create for this lease".into()))?;
            tx.execute(
                "UPDATE provider_operations SET state = 'FAILED', updated_wall_s = ?2
                 WHERE request_id = ?1",
                params![create.request_id, wall_s],
            )?;
            tx.execute(
                "UPDATE runtimes SET state = 'REMOVAL_CONFIRMED' WHERE runtime_id = ?1",
                params![create.runtime_id],
            )?;
            consume_calibration_in(&tx, lease_id, wall_s)?;
            release_in(&tx, lease_id, wall_s)?;
            "absence of an ambiguous create confirmed by hand"
        };
        stamp_removal_in(&tx, lease_id)?;
        // Keep the hold while another lease still needs a person or a provider answer. A
        // quarantined lease that can settle needs neither. Independent GCE holds also keep
        // the global flag latched.
        let unresolved: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM leases
             WHERE state IN ('UNKNOWN','STOP_REQUESTED')
                OR (quarantined = 1 AND state NOT IN ('RELEASED','VOIDED')
                    AND NOT (state = 'SETTLING' AND verified_subject_id IS NOT NULL)))
             OR EXISTS(SELECT 1 FROM gce_reconciliation_holds WHERE cleared_wall_s IS NULL)
             OR EXISTS(SELECT 1 FROM gce_leases WHERE state IN ('UNKNOWN', 'STOP_REQUESTED'))",
            [],
            |r| r.get(0),
        )?;
        if !unresolved {
            tx.execute(
                "UPDATE ledger_state SET reconciliation_pending = 0 WHERE id = 1",
                [],
            )?;
            tx.execute(
                "UPDATE account_ledger_state SET reconciliation_pending = 0",
                [],
            )?;
        }
        append_audit_event(
            &tx,
            wall_s,
            "CRITICAL",
            &format!("Lease {lease_id}: {closed}: {note}"),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The person closes a held estimate that the balance never showed.
    pub fn clear_unresolved_hold(
        &mut self,
        settlement_id: &str,
        note: &str,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (owner_id, period, held): (String, String, i64) = tx
            .query_row(
                "SELECT owner_id, budget_period, unresolved_mcu FROM settlements
                 WHERE settlement_id = ?1 AND resolution_branch = 'UNRESOLVED_HOLD'
                   AND resolved_wall_s IS NULL",
                params![settlement_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| {
                StoreError::Domain(format!("no open unresolved hold {settlement_id}"))
            })?;
        tx.execute(
            "UPDATE settlements SET resolved_wall_s = ?2, unresolved_mcu = 0
             WHERE settlement_id = ?1",
            params![settlement_id, wall_s],
        )?;
        tx.execute(
            "UPDATE owner_monthly_usage
             SET unresolved_mcu = MAX(unresolved_mcu - ?3, 0), updated_wall_s = ?4
             WHERE budget_period = ?1 AND owner_id = ?2",
            params![period, owner_id, held, wall_s],
        )?;
        append_audit_event(
            &tx,
            wall_s,
            "CRITICAL",
            &format!("Unresolved hold {settlement_id} ({held} mCU) closed by hand: {note}"),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Record a local connection to an active runtime. The URL is loopback only: a provider URL
    /// or token never reaches the ledger.
    pub fn open_connection(
        &mut self,
        lease_id: &str,
        connection_id: &str,
        loopback_url: &str,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let loopback = ["http://127.0.0.1:", "http://localhost:", "http://[::1]:"]
            .iter()
            .any(|prefix| loopback_url.starts_with(prefix));
        if !loopback || connection_id.is_empty() || loopback_url.contains(['?', '#', '@']) {
            return Err(StoreError::Domain(
                "a connection needs an ID and a plain loopback URL".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let lease = lease_in(&tx, lease_id)?;
        if lease.state != LeaseState::Active || lease.stop_requested_wall_s.is_some() {
            return Err(StoreError::Domain(format!(
                "lease {lease_id} is not active"
            )));
        }
        tx.execute(
            "INSERT INTO connections(connection_id, lease_id, loopback_url, created_wall_s)
             VALUES (?1, ?2, ?3, ?4)",
            params![connection_id, lease_id, loopback_url, wall_s],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Close one connection of a lease, or all of them. Returns how many were open.
    pub fn disconnect_connection(
        &mut self,
        lease_id: &str,
        connection_id: Option<&str>,
        wall_s: i64,
    ) -> Result<usize, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let closed = tx.execute(
            "UPDATE connections SET disconnected_wall_s = ?3
             WHERE lease_id = ?1 AND (?2 IS NULL OR connection_id = ?2)
               AND disconnected_wall_s IS NULL",
            params![lease_id, connection_id, wall_s],
        )?;
        tx.commit()?;
        Ok(closed)
    }

    /// Apply one complete runtime specification list of one Google account. It changes
    /// eligibility only, so a calibrated rate survives. A catalogue row that the list omits is
    /// not eligible for this account, and stays as it is for the others.
    pub fn upsert_account_hardware_eligibility(
        &mut self,
        profile_id: &str,
        verified_subject_id: &str,
        specs: &[(HardwareSpecKey, bool)],
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        upsert_account_eligibility_in(&tx, profile_id, verified_subject_id, specs, wall_s)?;
        tx.commit()?;
        Ok(())
    }

    /// Store one account check and, in the same transaction, what else the read showed: the
    /// hardware eligibility of the account, runtimes that no lease asked for and removed runtimes
    /// that appeared again. So no reader sees the new balance without the queued deletes.
    ///
    /// Returns true if a removed runtime appeared again.
    pub fn record_profile_observation_and_reconcile(
        &mut self,
        profile_id: &str,
        check: &ColabCheck,
        reconcile: Option<&ProfileReconcile>,
    ) -> Result<bool, StoreError> {
        validate_colab_check(check)?;
        let wall_s = check.checked_wall_s;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        insert_colab_check_in(&tx, profile_id, check)?;
        let mut reappeared = false;
        if let Some(read) = reconcile {
            require_hex64(&read.verified_subject_id, "verified subject")?;
            if let Some(ref email_hash) = read.verified_email_hash {
                require_hex64(email_hash, "verified email hash")?;
                tx.execute(
                    "UPDATE accounts SET verified_email_hash = ?1 WHERE profile_id = ?2",
                    params![email_hash, profile_id],
                )?;
                tx.execute(
                    "UPDATE account_agy_cache
                     SET is_active_cli_account = 0,
                         observed_wall_s = 0,
                         ok = 0,
                         payload_json = '',
                         verified_email_hash = NULL
                     WHERE profile_id = ?1
                       AND verified_email_hash IS NOT NULL
                       AND verified_email_hash <> ?2",
                    params![profile_id, email_hash],
                )?;
            }
            if let Some(specs) = &read.specs {
                upsert_account_eligibility_in(
                    &tx,
                    profile_id,
                    &read.verified_subject_id,
                    specs,
                    wall_s,
                )?;
            }
            for (runtime_id, hardware_key) in &read.runtimes {
                reappeared |= record_unowned_runtime_in(
                    &tx,
                    profile_id,
                    &read.verified_subject_id,
                    runtime_id,
                    hardware_key,
                    read.read_removal_seq,
                    wall_s,
                )?;
            }
        }
        tx.commit()?;
        Ok(reappeared)
    }

    /// Store a rate that a measurement run showed.
    pub fn record_calibrated_rate(
        &mut self,
        hardware_key: &str,
        rate_mcu_h: MilliCu,
        observed_vram_mb: Option<u64>,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        if rate_mcu_h.0 <= 0 {
            return Err(StoreError::Domain("a calibrated rate is positive".into()));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE hardware_catalog SET
                calibrated_rate_mcu_h = ?2,
                observed_vram_mb = COALESCE(?3, observed_vram_mb),
                rate_observed_wall_s = ?4,
                allocatable = eligible AND lane IS NOT NULL,
                updated_wall_s = ?4
             WHERE hardware_key = ?1",
            params![
                hardware_key,
                rate_mcu_h.0,
                observed_vram_mb.and_then(|v| i64::try_from(v).ok()),
                wall_s
            ],
        )?;
        if updated == 0 {
            return Err(StoreError::Domain(format!(
                "{hardware_key} is not in the hardware catalogue"
            )));
        }
        append_audit_event(
            &tx,
            wall_s,
            "INFO",
            &format!("Calibrated rate of {hardware_key}: {} mCU/h", rate_mcu_h.0),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The last verified reading at or before `from`, then each one up to `to`, oldest first.
    ///
    /// It reads only the rows of that span, so a long history does not slow the writer thread.
    pub fn verified_readings_from_baseline(
        &self,
        profile_id: &str,
        expected_subject_id: &str,
        from_wall_s: i64,
        to_wall_s: i64,
    ) -> Result<Vec<VerifiedColabReading>, StoreError> {
        let baseline: Option<i64> = self.conn.query_row(
            "SELECT MAX(checked_wall_s) FROM colab_checks
             WHERE profile_id = ?1 AND account_id = ?2 AND success = 1 AND checked_wall_s <= ?3",
            params![profile_id, expected_subject_id, from_wall_s],
            |r| r.get(0),
        )?;
        self.verified_readings(
            profile_id,
            expected_subject_id,
            baseline.unwrap_or(from_wall_s),
            to_wall_s,
        )
    }

    /// Successful verified readings of a profile in `[from, to]`, oldest first.
    pub fn verified_readings(
        &self,
        profile_id: &str,
        expected_subject_id: &str,
        from_wall_s: i64,
        to_wall_s: i64,
    ) -> Result<Vec<VerifiedColabReading>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT checked_wall_s, payload FROM colab_checks
             WHERE profile_id = ?1 AND account_id = ?2 AND success = 1
               AND checked_wall_s >= ?3 AND checked_wall_s <= ?4
             ORDER BY checked_wall_s ASC, seq ASC",
        )?;
        let rows = stmt.query_map(
            params![profile_id, expected_subject_id, from_wall_s, to_wall_s],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )?;
        let mut out = Vec::new();
        for row in rows {
            let (checked_wall_s, payload) = row?;
            if let Some(reading) =
                verified_reading_from(&payload, expected_subject_id, checked_wall_s)?
            {
                out.push(reading);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
