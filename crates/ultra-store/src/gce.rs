//! SQLite persistence for Phase 1 Standard GCE builder VM leases.
//!
//! All admission checks, approval consumption, single-row `gcp_spend_ledger` reservations,
//! lease transitions, and outbox intents run atomically inside `BEGIN IMMEDIATE` transactions.

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ultra_contract::{
    DEFAULT_PROFILE_ID, GceApprovalSummaryView, GceLeaseView, GceStatusView, GcpBillingView,
};
use ultra_domain::{
    AdmissionPolicy, GceAdmissionBlockReason, GceAdmissionDecision, GceAdmissionInput,
    GceApprovalBinding, GceBuildSpec, GceCreateOutcome, GceLeaseState, GceProvisioningModel,
    MicroUsd, PHASE1_GCE_DEFAULT_TAIL_S, PHASE1_GCE_MIN_TTL_S, Seconds, SleepPolicy,
    evaluate_gce_admission,
};
use uuid::Uuid;

use crate::{StoreError, append_audit_event, writer::LedgerWriter};

/// UTC year/month helper matching `budget_period_utc` (H. Hinnant civil-date math).
fn civil_year_month(wall_s: i64) -> (i64, i64) {
    let z = wall_s.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month)
}

fn utc_month_start_for(year: i64, month: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5; // day 1 of month -> 0-based offset within year starting March
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days.saturating_mul(86_400)
}

/// First Unix second of the UTC calendar month containing `wall_s`.
pub(crate) fn utc_month_start_wall_s(wall_s: i64) -> i64 {
    let (year, month) = civil_year_month(wall_s);
    utc_month_start_for(year, month)
}

/// First Unix second of the UTC calendar month immediately following `wall_s`.
pub(crate) fn utc_next_month_start_wall_s(wall_s: i64) -> i64 {
    let (year, month) = civil_year_month(wall_s);
    if month == 12 {
        utc_month_start_for(year + 1, 1)
    } else {
        utc_month_start_for(year, month + 1)
    }
}

/// UTC invoice month string (`YYYYMM`) matching `GcpBillingView.invoice_month`.
pub(crate) fn utc_invoice_month(wall_s: i64) -> String {
    let (year, month) = civil_year_month(wall_s);
    format!("{year:04}{month:02}")
}

/// Validate `build_id` as a safe single GCS path component and valid GCE label value
/// (lowercase ASCII letters, digits, hyphens, underscores; starts with letter/digit; 1..=48 chars).
fn is_valid_build_id(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 48
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// Unified monthly + trailing-hour local `gcp_spend_ledger` totals for a profile.
pub(crate) fn local_gcp_spend_for_window(
    conn: &Connection,
    profile_id: &str,
    wall_s: i64,
) -> Result<(i64, i64, i64), StoreError> {
    let month_start = utc_month_start_wall_s(wall_s);
    let next_month_start = utc_next_month_start_wall_s(wall_s);
    let hour_start = wall_s.saturating_sub(3_600);
    let monthly_settled: i64 = conn.query_row(
        "SELECT COALESCE(SUM(settled_uusd), 0) FROM gcp_spend_ledger
          WHERE profile_id = ?1 AND state = 'SETTLED'
            AND COALESCE(settled_wall_s, created_wall_s) >= ?2
            AND COALESCE(settled_wall_s, created_wall_s) < ?3",
        params![profile_id, month_start, next_month_start],
        |r| r.get(0),
    )?;
    let monthly_reserved: i64 = conn.query_row(
        "SELECT COALESCE(SUM(reserved_uusd), 0) FROM gcp_spend_ledger
          WHERE profile_id = ?1 AND state = 'RESERVED'",
        params![profile_id],
        |r| r.get(0),
    )?;
    let trailing_hour: i64 = conn.query_row(
        "SELECT COALESCE(SUM(CASE WHEN state = 'RESERVED' THEN reserved_uusd ELSE settled_uusd END), 0)
           FROM gcp_spend_ledger
          WHERE profile_id = ?1
            AND (
                state = 'RESERVED'
                OR (state = 'SETTLED' AND COALESCE(settled_wall_s, created_wall_s) >= ?2)
            )",
        params![profile_id, hour_start],
        |r| r.get(0),
    )?;
    Ok((monthly_settled, monthly_reserved, trailing_hour))
}

/// Monthly UTC settled GCP consumption and open cross-month reservations for one owner.
pub(crate) fn owner_monthly_gcp_used_and_reserved(
    conn: &Connection,
    owner_id: &str,
    wall_s: i64,
) -> Result<(i64, i64), StoreError> {
    let month_start = utc_month_start_wall_s(wall_s);
    let next_month_start = utc_next_month_start_wall_s(wall_s);
    let monthly_settled: i64 = conn.query_row(
        "SELECT COALESCE(SUM(settled_uusd), 0) FROM gcp_spend_ledger
          WHERE owner_id = ?1 AND state = 'SETTLED'
            AND COALESCE(settled_wall_s, created_wall_s) >= ?2
            AND COALESCE(settled_wall_s, created_wall_s) < ?3",
        params![owner_id, month_start, next_month_start],
        |r| r.get(0),
    )?;
    let open_reserved: i64 = conn.query_row(
        "SELECT COALESCE(SUM(reserved_uusd), 0) FROM gcp_spend_ledger
          WHERE owner_id = ?1 AND state = 'RESERVED'",
        params![owner_id],
        |r| r.get(0),
    )?;
    Ok((monthly_settled, open_reserved))
}

fn read_cached_gcp_billing(
    conn: &Connection,
    profile_id: &str,
) -> Result<Option<GcpBillingView>, StoreError> {
    let has_acct: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='account_telemetry_cache')",
        [],
        |r| r.get(0),
    )?;
    if has_acct {
        let payload: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM account_telemetry_cache
                  WHERE profile_id = ?1 AND source_key = 'gcp_billing'",
                params![profile_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(p) = payload
            && let Ok(parsed) = serde_json::from_str::<GcpBillingView>(&p)
        {
            return Ok(Some(parsed));
        }
    }
    if profile_id == DEFAULT_PROFILE_ID {
        let has_live: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='live_telemetry_cache')",
            [],
            |r| r.get(0),
        )?;
        if has_live {
            let payload: Option<String> = conn
                .query_row(
                    "SELECT payload_json FROM live_telemetry_cache WHERE source_key = 'gcp_billing'",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(p) = payload
                && let Ok(parsed) = serde_json::from_str::<GcpBillingView>(&p)
            {
                return Ok(Some(parsed));
            }
        }
    }
    Ok(None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewGceApproval {
    pub approval_id: String,
    pub profile_id: String,
    pub verified_subject_id: String,
    pub owner_id: String,
    pub spec: GceBuildSpec,
    pub max_ttl_s: Seconds,
    pub max_reservation_uusd: MicroUsd,
    pub created_wall_s: i64,
    pub expires_wall_s: i64,
    pub human_auth_nonce: String,
    pub canonical_request_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GceAdmissionRequest {
    pub idempotency_key: String,
    pub approval_id: String,
    pub build_id: String,
    pub spec: GceBuildSpec,
    pub ttl_s: Seconds,
    pub tail_s: Option<Seconds>,
    pub wall_s: i64,
    pub monotonic_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GceAdmissionOutcome {
    pub lease_id: Option<String>,
    pub decision: GceAdmissionDecision,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GceLeaseRecord {
    pub lease_id: String,
    pub profile_id: String,
    pub verified_subject_id: String,
    pub owner_id: String,
    pub approval_id: String,
    pub spend_entry_id: i64,
    pub build_id: String,
    pub request_uuid: String,
    pub instance_name: String,
    pub numeric_instance_id: Option<String>,
    pub project_id: String,
    pub zone: String,
    pub machine_type: String,
    pub disk_size_gb: u32,
    pub provisioning_model: GceProvisioningModel,
    pub spec: GceBuildSpec,
    pub state: GceLeaseState,
    pub sleep_policy: SleepPolicy,
    pub hourly_rate_uusd: MicroUsd,
    pub reserved_uusd: MicroUsd,
    pub settled_uusd: Option<MicroUsd>,
    pub ttl_s: Seconds,
    pub tail_s: Seconds,
    pub created_wall_s: i64,
    pub started_wall_s: Option<i64>,
    pub deadline_wall_s: Option<i64>,
    pub deadline_monotonic_ns: Option<u64>,
    pub stop_requested_wall_s: Option<i64>,
    pub release_confirmed_wall_s: Option<i64>,
    pub settled_wall_s: Option<i64>,
    pub create_operation_name: Option<String>,
    pub create_sent: bool,
    pub create_refused: bool,
    pub create_outcome: GceCreateOutcome,
    pub last_create_attempt_wall_s: Option<i64>,
    pub absence_checks: i64,
    pub first_absence_wall_s: Option<i64>,
    pub output_manifest_uri: String,
    pub last_error: Option<String>,
}

impl GceLeaseRecord {
    pub fn to_view(&self) -> GceLeaseView {
        GceLeaseView {
            lease_id: self.lease_id.clone(),
            profile_id: self.profile_id.clone(),
            owner_id: self.owner_id.clone(),
            build_id: self.build_id.clone(),
            instance_name: self.instance_name.clone(),
            numeric_instance_id: self.numeric_instance_id.clone(),
            project_id: self.project_id.clone(),
            zone: self.zone.clone(),
            machine_type: self.machine_type.clone(),
            disk_size_gb: self.disk_size_gb,
            state: self.state,
            sleep_policy: self.sleep_policy,
            hourly_rate_uusd: self.hourly_rate_uusd,
            reserved_uusd: self.reserved_uusd,
            settled_uusd: self.settled_uusd,
            ttl_s: self.ttl_s,
            tail_s: self.tail_s,
            created_wall_s: self.created_wall_s,
            deadline_wall_s: self.deadline_wall_s,
            stop_requested_wall_s: self.stop_requested_wall_s,
            release_confirmed_wall_s: self.release_confirmed_wall_s,
            output_manifest_uri: self.output_manifest_uri.clone(),
            last_error: self.last_error.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GceOutboxItem {
    pub outbox_id: i64,
    pub lease_id: String,
    pub effect_kind: String,
    pub request_uuid: String,
    pub status: String,
    pub attempts: i64,
}

fn parse_sleep_policy(s: &str) -> SleepPolicy {
    if s == "KEEP_RUNNING" {
        SleepPolicy::KeepRunning
    } else {
        SleepPolicy::StopOnSleep
    }
}

fn sleep_policy_str(p: SleepPolicy) -> &'static str {
    match p {
        SleepPolicy::StopOnSleep => "STOP_ON_SLEEP",
        SleepPolicy::KeepRunning => "KEEP_RUNNING",
    }
}

fn read_gce_lease_row(r: &rusqlite::Row<'_>) -> Result<GceLeaseRecord, rusqlite::Error> {
    let spec_json: String = r.get(15)?;
    let spec: GceBuildSpec = serde_json::from_str(&spec_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(15, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let prov_s: String = r.get(14)?;
    let state_s: String = r.get(16)?;
    let sleep_s: String = r.get(17)?;
    Ok(GceLeaseRecord {
        lease_id: r.get(0)?,
        profile_id: r.get(1)?,
        verified_subject_id: r.get(2)?,
        owner_id: r.get(3)?,
        approval_id: r.get(4)?,
        spend_entry_id: r.get(5)?,
        build_id: r.get(6)?,
        request_uuid: r.get(7)?,
        instance_name: r.get(8)?,
        numeric_instance_id: r.get(9)?,
        project_id: r.get(10)?,
        zone: r.get(11)?,
        machine_type: r.get(12)?,
        disk_size_gb: u32::try_from(r.get::<_, i64>(13)?).unwrap_or(0),
        provisioning_model: GceProvisioningModel::parse(&prov_s)
            .unwrap_or(GceProvisioningModel::Standard),
        spec,
        state: GceLeaseState::parse(&state_s).unwrap_or(GceLeaseState::Unknown),
        sleep_policy: parse_sleep_policy(&sleep_s),
        hourly_rate_uusd: MicroUsd(r.get(18)?),
        reserved_uusd: MicroUsd(r.get(19)?),
        settled_uusd: r.get::<_, Option<i64>>(20)?.map(MicroUsd),
        ttl_s: Seconds(u64::try_from(r.get::<_, i64>(21)?).unwrap_or(0)),
        tail_s: Seconds(u64::try_from(r.get::<_, i64>(22)?).unwrap_or(0)),
        created_wall_s: r.get(23)?,
        started_wall_s: r.get(24)?,
        deadline_wall_s: r.get(25)?,
        deadline_monotonic_ns: r
            .get::<_, Option<i64>>(26)?
            .and_then(|v| u64::try_from(v).ok()),
        stop_requested_wall_s: r.get(27)?,
        release_confirmed_wall_s: r.get(28)?,
        settled_wall_s: r.get(29)?,
        create_operation_name: r.get(30)?,
        create_sent: r.get::<_, i64>(31)? != 0,
        create_refused: r.get::<_, i64>(32)? != 0,
        create_outcome: r
            .get::<_, String>(33)
            .ok()
            .and_then(|s| GceCreateOutcome::parse(&s))
            .unwrap_or(GceCreateOutcome::Ambiguous),
        last_create_attempt_wall_s: r.get(34)?,
        absence_checks: r.get(35)?,
        first_absence_wall_s: r.get(36)?,
        output_manifest_uri: r.get(37)?,
        last_error: r.get(38)?,
    })
}

const GCE_LEASE_SELECT: &str = "
    SELECT lease_id, profile_id, verified_subject_id, owner_id, approval_id, spend_entry_id,
           build_id, request_uuid, instance_name, numeric_instance_id, project_id, zone,
           machine_type, disk_size_gb, provisioning_model, spec_json, state, sleep_policy,
           hourly_rate_uusd, reserved_uusd, settled_uusd, ttl_s, tail_s, created_wall_s,
           started_wall_s, deadline_wall_s, deadline_monotonic_ns, stop_requested_wall_s,
           release_confirmed_wall_s, settled_wall_s, create_operation_name, create_sent,
           create_refused, create_outcome, last_create_attempt_wall_s, absence_checks,
           first_absence_wall_s, output_manifest_uri, last_error
      FROM gce_leases";

pub(crate) fn read_open_gce_lease_ids(conn: &Connection) -> Result<Vec<String>, StoreError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='gce_leases')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT lease_id FROM gce_leases WHERE state NOT IN ('SETTLED', 'VOIDED') ORDER BY lease_id ASC",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(StoreError::from)
}

pub(crate) type GceStopBatch = (Vec<String>, Vec<i64>, Vec<String>);

pub(crate) fn stop_gce_leases_in_tx(
    tx: &Transaction<'_>,
    ids: &[String],
    reason: &str,
    wall_s: i64,
) -> Result<GceStopBatch, StoreError> {
    let mut affected = Vec::new();
    let mut outbox_ids = Vec::new();
    let mut voided = Vec::new();
    for id in ids {
        let row: Option<(String, i64, i64)> = tx
            .query_row(
                "SELECT state, create_sent, spend_entry_id FROM gce_leases WHERE lease_id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((state_s, create_sent, spend_entry_id)) = row else {
            continue;
        };
        let state = GceLeaseState::parse(&state_s).unwrap_or(GceLeaseState::Unknown);
        if state.is_terminal() || state == GceLeaseState::ReleaseConfirmed {
            continue;
        }
        affected.push(id.clone());
        tx.execute(
            "UPDATE gce_leases SET stop_requested_wall_s = COALESCE(stop_requested_wall_s, ?2) WHERE lease_id = ?1",
            params![id, wall_s],
        )?;
        if create_sent == 0 && matches!(state, GceLeaseState::Reserved | GceLeaseState::Starting) {
            // Unsent create: void lease and cancel the single gcp_spend_ledger reservation row.
            voided.push(id.clone());
            tx.execute(
                "UPDATE gce_leases
                    SET state = 'VOIDED',
                        create_outcome = 'REFUSED',
                        create_refused = 1,
                        last_error = ?2
                  WHERE lease_id = ?1",
                params![id, reason],
            )?;
            tx.execute(
                "UPDATE gce_outbox SET status = 'ACKED', updated_wall_s = ?2
                  WHERE lease_id = ?1 AND effect_kind = 'CREATE_INSTANCE' AND status = 'PENDING'",
                params![id, wall_s],
            )?;
            tx.execute(
                "UPDATE gcp_spend_ledger SET state = 'CANCELLED', settled_uusd = 0, settled_wall_s = ?2
                  WHERE entry_id = ?1 AND state = 'RESERVED'",
                params![spend_entry_id, wall_s],
            )?;
            append_audit_event(
                tx,
                wall_s,
                "INFO",
                &format!("GCE lease {id} voided before dispatch ({reason}); reservation cancelled"),
            )?;
        } else {
            tx.execute(
                "UPDATE gce_leases SET state = 'STOP_REQUESTED', last_error = ?2 WHERE lease_id = ?1",
                params![id, reason],
            )?;
            let del_key = format!("gce-del:{id}");
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT outbox_id FROM gce_outbox WHERE idempotency_key = ?1",
                    params![del_key],
                    |r| r.get(0),
                )
                .optional()?;
            let oid = if let Some(eid) = existing {
                eid
            } else {
                let req_uuid = Uuid::new_v4().to_string();
                tx.execute(
                    "INSERT INTO gce_outbox(idempotency_key, lease_id, effect_kind, request_uuid, status, attempts, created_wall_s, updated_wall_s)
                     VALUES (?1, ?2, 'DELETE_INSTANCE', ?3, 'PENDING', 0, ?4, ?4)",
                    params![del_key, id, req_uuid, wall_s],
                )?;
                tx.last_insert_rowid()
            };
            outbox_ids.push(oid);
            append_audit_event(
                tx,
                wall_s,
                "WARN",
                &format!("GCE lease {id} stop latched ({reason})"),
            )?;
        }
    }
    Ok((affected, outbox_ids, voided))
}

impl LedgerWriter {
    pub fn issue_gce_approval(&mut self, approval: &NewGceApproval) -> Result<(), StoreError> {
        let spec_json = serde_json::to_string(&approval.spec)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO gce_approvals(
                approval_id, profile_id, verified_subject_id, owner_id, spec_json,
                max_ttl_s, max_reservation_uusd, created_wall_s, expires_wall_s,
                human_auth_nonce, canonical_request_sha256
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                approval.approval_id,
                approval.profile_id,
                approval.verified_subject_id,
                approval.owner_id,
                spec_json,
                i64::try_from(approval.max_ttl_s.0).unwrap_or(i64::MAX),
                approval.max_reservation_uusd.0,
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
                "GCE approval issued: {} ({} · {} · {} · max {})",
                approval.approval_id,
                approval.owner_id,
                approval.spec.machine_type,
                approval.spec.zone,
                approval.max_reservation_uusd.format_usd()
            ),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn admit_gce_lease(
        &mut self,
        policy: &AdmissionPolicy,
        req: &GceAdmissionRequest,
    ) -> Result<GceAdmissionOutcome, StoreError> {
        let idem_key = format!("gce-admit:{}", req.idempotency_key);
        let cmd_sha = hex::encode(Sha256::digest(serde_json::to_vec(&(
            &req.approval_id,
            &req.build_id,
            &req.spec,
            req.ttl_s,
            req.tail_s,
        ))?));

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some((saved_sha, saved_resp)) = tx
            .query_row(
                "SELECT command_sha256, response_json FROM idempotency_keys WHERE idempotency_key = ?1",
                params![idem_key],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        {
            if saved_sha != cmd_sha {
                return Err(StoreError::IdempotencyConflict(idem_key));
            }
            return Ok(serde_json::from_str(&saved_resp)?);
        }

        let recon_pending: bool = tx.query_row(
            "SELECT reconciliation_pending <> 0 FROM ledger_state WHERE id = 1",
            [],
            |r| r.get(0),
        )?;
        let verified_subject: Option<String> = tx
            .query_row(
                "SELECT verified_subject_id FROM accounts WHERE profile_id = ?1",
                params![req.spec.profile_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let owner_gcp_limit: Option<i64> = tx
            .query_row(
                "SELECT gcp_limit_uusd FROM owner_budgets WHERE owner_id = ?1",
                params![req.spec.owner_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(gcp_limit) = owner_gcp_limit else {
            return Err(StoreError::OwnerNotFound(req.spec.owner_id.clone()));
        };
        let (owner_monthly_settled, open_reserved_for_owner) =
            owner_monthly_gcp_used_and_reserved(&tx, &req.spec.owner_id, req.wall_s)?;
        let owner_remaining = MicroUsd(
            gcp_limit
                .saturating_sub(owner_monthly_settled)
                .saturating_sub(open_reserved_for_owner),
        );

        let (monthly_settled_local, monthly_reserved, trailing_hour_local) =
            local_gcp_spend_for_window(&tx, &req.spec.profile_id, req.wall_s)?;
        let current_invoice_month = utc_invoice_month(req.wall_s);
        let (monthly_settled, trailing_hour) =
            match read_cached_gcp_billing(&tx, &req.spec.profile_id)? {
                Some(b) if b.error.is_none() && b.invoice_month == current_invoice_month => (
                    monthly_settled_local.max(b.gross_uusd.0),
                    trailing_hour_local.max(b.hourly_gross_uusd.0),
                ),
                _ => (monthly_settled_local, trailing_hour_local),
            };
        let open_gce_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM gce_leases WHERE state NOT IN ('SETTLED', 'VOIDED')",
            [],
            |r| r.get(0),
        )?;
        let normalized_manifest_uri = format!(
            "{}/{}/manifest.json",
            req.spec.output_gcs_prefix.trim_end_matches('/'),
            req.build_id
        );
        let duplicate_build: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM gce_leases WHERE build_id = ?1 OR output_manifest_uri = ?2)",
            params![req.build_id, normalized_manifest_uri],
            |r| r.get(0),
        )?;

        let approval_binding: Option<GceApprovalBinding> = tx
            .query_row(
                "SELECT spec_json, verified_subject_id, max_ttl_s, max_reservation_uusd,
                        expires_wall_s, consumed_by_lease_id IS NOT NULL, revoked_wall_s IS NOT NULL
                   FROM gce_approvals WHERE approval_id = ?1",
                params![req.approval_id],
                |r| {
                    let spec_s: String = r.get(0)?;
                    let spec: GceBuildSpec = serde_json::from_str(&spec_s).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            0,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?;
                    Ok(GceApprovalBinding {
                        spec,
                        verified_subject_id: r.get(1)?,
                        max_ttl_s: Seconds(u64::try_from(r.get::<_, i64>(2)?).unwrap_or(0)),
                        max_reservation_uusd: MicroUsd(r.get(3)?),
                        expires_wall_s: r.get(4)?,
                        consumed: r.get::<_, i64>(5)? != 0,
                        revoked: r.get::<_, i64>(6)? != 0,
                    })
                },
            )
            .optional()?;

        let tail_s = req.tail_s.unwrap_or(Seconds(PHASE1_GCE_DEFAULT_TAIL_S));
        let mut decision = evaluate_gce_admission(
            policy,
            &GceAdmissionInput {
                now_wall_s: req.wall_s,
                spec: req.spec.clone(),
                verified_subject_id: verified_subject.clone(),
                ttl_s: req.ttl_s,
                tail_s,
                reconciliation_pending: recon_pending,
                open_gce_lease_count: usize::try_from(open_gce_count.max(0)).unwrap_or(usize::MAX),
                monthly_settled_uusd: MicroUsd(monthly_settled),
                monthly_reserved_in_flight_uusd: MicroUsd(monthly_reserved),
                trailing_hour_spend_uusd: MicroUsd(trailing_hour),
                owner_remaining_uusd: owner_remaining,
                approval: approval_binding,
            },
        );
        if !is_valid_build_id(&req.build_id) {
            decision.allowed = false;
            decision.reasons.push(GceAdmissionBlockReason::InvalidSpec {
                field: "build_id".into(),
            });
        } else if duplicate_build {
            decision.allowed = false;
            decision
                .reasons
                .push(GceAdmissionBlockReason::DuplicateBuildDestination {
                    build_id: req.build_id.clone(),
                });
        }

        if !decision.allowed {
            let outcome = GceAdmissionOutcome {
                lease_id: None,
                decision,
            };
            let resp_json = serde_json::to_string(&outcome)?;
            tx.execute(
                "INSERT INTO idempotency_keys(idempotency_key, command_sha256, response_json, created_wall_s)
                 VALUES (?1, ?2, ?3, ?4)",
                params![idem_key, cmd_sha, resp_json, req.wall_s],
            )?;
            tx.commit()?;
            return Ok(outcome);
        }

        let lease_id = format!("gce-{}", &Uuid::new_v4().simple().to_string()[..12]);
        let request_uuid = Uuid::new_v4().to_string();
        let instance_name = format!(
            "uc-iso-{}",
            &Uuid::new_v4().simple().to_string()[..16]
        );
        let output_manifest_uri = normalized_manifest_uri;
        let spec_json = serde_json::to_string(&req.spec)?;
        let verified_subject = verified_subject.ok_or_else(|| {
            StoreError::Domain("verified subject disappeared during admission".into())
        })?;

        // 1. Single reservation row in gcp_spend_ledger.
        let spend_key = format!("gce-spend:{lease_id}");
        tx.execute(
            "INSERT INTO gcp_spend_ledger(
                idempotency_key, owner_id, project_id, route, reserved_uusd, state, created_wall_s, profile_id
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'RESERVED', ?6, ?7)",
            params![
                spend_key,
                req.spec.owner_id,
                req.spec.project_id,
                format!("gce:{}:{}", req.spec.machine_type, req.spec.zone),
                decision.reserved_uusd.0,
                req.wall_s,
                req.spec.profile_id,
            ],
        )?;
        let spend_entry_id = tx.last_insert_rowid();

        // 2. Consume approval atomically.
        tx.execute(
            "UPDATE gce_approvals SET consumed_by_lease_id = ?2, consumed_wall_s = ?3
              WHERE approval_id = ?1 AND consumed_by_lease_id IS NULL AND revoked_wall_s IS NULL",
            params![req.approval_id, lease_id, req.wall_s],
        )?;

        // 3. Insert lease & CREATE_INSTANCE outbox intent.
        let deadline_wall_s = req.wall_s.saturating_add(i64::try_from(req.ttl_s.0).unwrap_or(3_600));
        let deadline_mono = i64::try_from(
            req.monotonic_ns
                .saturating_add(req.ttl_s.0.saturating_mul(1_000_000_000)),
        )
        .ok();
        tx.execute(
            "INSERT INTO gce_leases(
                lease_id, idempotency_key, profile_id, verified_subject_id, owner_id,
                approval_id, spend_entry_id, build_id, request_uuid, instance_name,
                project_id, zone, machine_type, disk_size_gb, provisioning_model,
                spec_json, state, sleep_policy, hourly_rate_uusd, reserved_uusd,
                ttl_s, tail_s, created_wall_s, deadline_wall_s, deadline_monotonic_ns,
                output_manifest_uri
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9, ?10,
                ?11, ?12, ?13, ?14, ?15,
                ?16, 'RESERVED', ?17, ?18, ?19,
                ?20, ?21, ?22, ?23, ?24,
                ?25
             )",
            params![
                lease_id,
                idem_key,
                req.spec.profile_id,
                verified_subject,
                req.spec.owner_id,
                req.approval_id,
                spend_entry_id,
                req.build_id,
                request_uuid,
                instance_name,
                req.spec.project_id,
                req.spec.zone,
                req.spec.machine_type,
                i64::from(req.spec.disk_size_gb),
                req.spec.provisioning_model.as_str(),
                spec_json,
                sleep_policy_str(req.spec.sleep_policy),
                decision.hourly_rate_uusd.0,
                decision.reserved_uusd.0,
                i64::try_from(req.ttl_s.0).unwrap_or(3_600),
                i64::try_from(tail_s.0).unwrap_or(300),
                req.wall_s,
                deadline_wall_s,
                deadline_mono,
                output_manifest_uri,
            ],
        )?;
        tx.execute(
            "INSERT INTO gce_outbox(idempotency_key, lease_id, effect_kind, request_uuid, status, attempts, created_wall_s, updated_wall_s)
             VALUES (?1, ?2, 'CREATE_INSTANCE', ?3, 'PENDING', 0, ?4, ?4)",
            params![format!("gce-create:{lease_id}"), lease_id, request_uuid, req.wall_s],
        )?;
        append_audit_event(
            &tx,
            req.wall_s,
            "INFO",
            &format!(
                "GCE lease admitted: {lease_id} ({instance_name}, {}, reserved {})",
                req.spec.machine_type,
                decision.reserved_uusd.format_usd()
            ),
        )?;

        let outcome = GceAdmissionOutcome {
            lease_id: Some(lease_id),
            decision,
        };
        let resp_json = serde_json::to_string(&outcome)?;
        tx.execute(
            "INSERT INTO idempotency_keys(idempotency_key, command_sha256, response_json, created_wall_s)
             VALUES (?1, ?2, ?3, ?4)",
            params![idem_key, cmd_sha, resp_json, req.wall_s],
        )?;
        tx.commit()?;
        Ok(outcome)
    }

    pub fn begin_gce_create_send(
        &mut self,
        lease_id: &str,
        wall_s: i64,
        monotonic_ns: u64,
    ) -> Result<Option<u64>, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        type BeginSendRow = (String, Option<i64>, i64, Option<i64>, Option<i64>, i64, i64);
        let row: Option<BeginSendRow> = tx
            .query_row(
                "SELECT state, stop_requested_wall_s, create_sent, deadline_wall_s,
                        deadline_monotonic_ns, ttl_s, spend_entry_id
                   FROM gce_leases WHERE lease_id = ?1",
                params![lease_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((state_s, stop_at, create_sent, deadline_wall, deadline_mono, ttl_s, spend_id)) =
            row
        else {
            return Ok(None);
        };
        if state_s != "RESERVED" || stop_at.is_some() || create_sent != 0 {
            return Ok(None);
        }
        let rem_wall = deadline_wall.map(|d| d.saturating_sub(wall_s));
        let rem_mono_s = deadline_mono
            .and_then(|m| u64::try_from(m).ok())
            .map(|m| m.saturating_sub(monotonic_ns) / 1_000_000_000);
        let mono_expired = deadline_mono
            .and_then(|m| u64::try_from(m).ok())
            .is_some_and(|m| monotonic_ns >= m);
        let wall_expired = deadline_wall.is_some_and(|d| wall_s >= d);
        let min_ttl_i64 = i64::try_from(PHASE1_GCE_MIN_TTL_S).unwrap_or(30);
        let wall_too_short = rem_wall.is_some_and(|r| r < min_ttl_i64);
        let mono_too_short = rem_mono_s.is_some_and(|r| r < PHASE1_GCE_MIN_TTL_S);
        if wall_expired || mono_expired || wall_too_short || mono_too_short {
            tx.execute(
                "UPDATE gce_leases
                    SET state = 'VOIDED',
                        create_refused = 1,
                        create_outcome = 'REFUSED',
                        last_error = 'expired before dispatch'
                  WHERE lease_id = ?1",
                params![lease_id],
            )?;
            tx.execute(
                "UPDATE gcp_spend_ledger
                    SET state = 'CANCELLED', settled_uusd = 0, settled_wall_s = ?2
                  WHERE entry_id = ?1 AND state = 'RESERVED'",
                params![spend_id, wall_s],
            )?;
            tx.execute(
                "UPDATE gce_outbox SET status = 'ACKED', last_error = 'expired before dispatch', updated_wall_s = ?2
                  WHERE lease_id = ?1 AND effect_kind = 'CREATE_INSTANCE'",
                params![lease_id, wall_s],
            )?;
            append_audit_event(
                &tx,
                wall_s,
                "WARN",
                &format!("GCE lease {lease_id} expired before dispatch; voided and reservation cancelled"),
            )?;
            tx.commit()?;
            return Ok(None);
        }
        let base_ttl = u64::try_from(ttl_s.max(0)).unwrap_or(0);
        let mut effective_ttl = base_ttl;
        if let Some(r) = rem_wall {
            effective_ttl = effective_ttl.min(u64::try_from(r.max(0)).unwrap_or(0));
        }
        if let Some(r) = rem_mono_s {
            effective_ttl = effective_ttl.min(r);
        }
        tx.execute(
            "UPDATE gce_leases
                SET state = 'STARTING',
                    create_sent = 1,
                    create_outcome = 'DISPATCHED',
                    started_wall_s = ?2,
                    last_create_attempt_wall_s = ?2
              WHERE lease_id = ?1",
            params![lease_id, wall_s],
        )?;
        tx.execute(
            "UPDATE gce_outbox SET status = 'DISPATCHED', attempts = attempts + 1, updated_wall_s = ?2
              WHERE lease_id = ?1 AND effect_kind = 'CREATE_INSTANCE'",
            params![lease_id, wall_s],
        )?;
        tx.commit()?;
        Ok(Some(effective_ttl))
    }

    pub fn record_gce_create_accepted(
        &mut self,
        lease_id: &str,
        operation_name: &str,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        if operation_name.trim().is_empty() {
            return Err(StoreError::Domain(
                "GCE create operation_name cannot be empty".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE gce_leases
                SET create_operation_name = ?2,
                    create_outcome = 'OPERATION_PENDING',
                    last_create_attempt_wall_s = ?3,
                    absence_checks = 0,
                    first_absence_wall_s = NULL
              WHERE lease_id = ?1
                AND state NOT IN ('SETTLED', 'VOIDED', 'RELEASE_CONFIRMED')
                AND (
                    create_outcome IN ('UNSENT', 'DISPATCHED', 'AMBIGUOUS')
                    OR (create_outcome = 'OPERATION_PENDING' AND create_operation_name = ?2)
                )",
            params![lease_id, operation_name, wall_s],
        )?;
        if updated > 0 {
            tx.execute(
                "UPDATE gce_outbox SET status = 'ACKED', updated_wall_s = ?2
                  WHERE lease_id = ?1 AND effect_kind = 'CREATE_INSTANCE' AND status <> 'ACKED'",
                params![lease_id, wall_s],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn record_gce_create_op_succeeded(
        &mut self,
        lease_id: &str,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE gce_leases
                SET create_outcome = 'SUCCEEDED',
                    last_create_attempt_wall_s = COALESCE(last_create_attempt_wall_s, ?2)
              WHERE lease_id = ?1
                AND state NOT IN ('SETTLED', 'VOIDED')
                AND create_outcome IN ('DISPATCHED', 'OPERATION_PENDING', 'AMBIGUOUS', 'SUCCEEDED')",
            params![lease_id, wall_s],
        )?;
        if updated > 0 {
            tx.execute(
                "UPDATE gce_outbox SET status = 'ACKED', updated_wall_s = ?2
                  WHERE lease_id = ?1 AND effect_kind = 'CREATE_INSTANCE' AND status <> 'ACKED'",
                params![lease_id, wall_s],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn record_gce_create_refusal(
        &mut self,
        lease_id: &str,
        reason: &str,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let spend_entry_id: Option<i64> = tx
            .query_row(
                "SELECT spend_entry_id FROM gce_leases
                  WHERE lease_id = ?1
                    AND state IN ('RESERVED', 'STARTING', 'STOP_REQUESTED', 'UNKNOWN')
                    AND create_outcome NOT IN ('SUCCEEDED', 'REFUSED')",
                params![lease_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(spend_id) = spend_entry_id else {
            return Ok(());
        };
        tx.execute(
            "UPDATE gce_leases
                SET create_refused = 1,
                    create_outcome = 'REFUSED',
                    state = 'VOIDED',
                    last_error = ?2
              WHERE lease_id = ?1",
            params![lease_id, reason],
        )?;
        tx.execute(
            "UPDATE gcp_spend_ledger SET state = 'CANCELLED', settled_uusd = 0, settled_wall_s = ?2
              WHERE entry_id = ?1 AND state = 'RESERVED'",
            params![spend_id, wall_s],
        )?;
        tx.execute(
            "UPDATE gce_outbox SET status = 'ACKED', last_error = ?2, updated_wall_s = ?3
              WHERE lease_id = ?1 AND effect_kind IN ('CREATE_INSTANCE', 'DELETE_INSTANCE') AND status <> 'ACKED'",
            params![lease_id, reason, wall_s],
        )?;
        append_audit_event(
            &tx,
            wall_s,
            "WARN",
            &format!("GCE create refused for {lease_id}: {reason}; lease voided and reservation cancelled"),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_gce_create_ambiguous(
        &mut self,
        lease_id: &str,
        reason: &str,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE gce_leases
                SET state = CASE WHEN state = 'STOP_REQUESTED' THEN 'STOP_REQUESTED' ELSE 'UNKNOWN' END,
                    create_outcome = 'AMBIGUOUS',
                    last_create_attempt_wall_s = ?3,
                    absence_checks = 0,
                    first_absence_wall_s = NULL,
                    last_error = ?2
              WHERE lease_id = ?1
                AND state NOT IN ('SETTLED', 'VOIDED', 'RELEASE_CONFIRMED')
                AND create_outcome IN ('UNSENT', 'DISPATCHED', 'AMBIGUOUS')",
            params![lease_id, reason, wall_s],
        )?;
        if updated > 0 {
            tx.execute(
                "UPDATE gce_outbox SET status = 'FAILED', last_error = ?2, updated_wall_s = ?3
                  WHERE lease_id = ?1 AND effect_kind = 'CREATE_INSTANCE' AND status <> 'ACKED'",
                params![lease_id, reason, wall_s],
            )?;
            append_audit_event(
                &tx,
                wall_s,
                "WARN",
                &format!("GCE create outcome ambiguous for {lease_id}: {reason}; holding reservation"),
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Persist the first verified provider numeric instance ID before deletion.
    /// Fails if a different numeric ID is already recorded for the lease.
    pub fn record_gce_numeric_id(
        &mut self,
        lease_id: &str,
        numeric_id: &str,
    ) -> Result<(), StoreError> {
        if numeric_id.is_empty() || !numeric_id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(StoreError::Domain(format!(
                "invalid numeric GCE instance ID '{numeric_id}'"
            )));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<Option<String>> = tx
            .query_row(
                "SELECT numeric_instance_id FROM gce_leases WHERE lease_id = ?1",
                params![lease_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current) = existing else {
            return Err(StoreError::LeaseNotFound(lease_id.into()));
        };
        if let Some(ref cur) = current {
            if cur != numeric_id {
                return Err(StoreError::Domain(format!(
                    "numeric GCE instance ID mismatch for {lease_id}: recorded {cur}, observed {numeric_id}"
                )));
            }
            return Ok(());
        }
        tx.execute(
            "UPDATE gce_leases SET numeric_instance_id = ?2
              WHERE lease_id = ?1 AND numeric_instance_id IS NULL",
            params![lease_id, numeric_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_gce_absence_observation(
        &mut self,
        lease_id: &str,
        wall_s: i64,
    ) -> Result<(i64, i64), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE gce_leases
                SET absence_checks = absence_checks + 1,
                    first_absence_wall_s = COALESCE(first_absence_wall_s, ?2)
              WHERE lease_id = ?1 AND state NOT IN ('SETTLED', 'VOIDED')",
            params![lease_id, wall_s],
        )?;
        let out: (i64, i64) = tx.query_row(
            "SELECT absence_checks, COALESCE(first_absence_wall_s, ?2) FROM gce_leases WHERE lease_id = ?1",
            params![lease_id, wall_s],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        tx.commit()?;
        Ok(out)
    }

    pub fn reset_gce_absence_observations(&mut self, lease_id: &str) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE gce_leases SET absence_checks = 0, first_absence_wall_s = NULL WHERE lease_id = ?1",
            params![lease_id],
        )?;
        Ok(())
    }

    pub fn record_gce_reconciliation_hold(
        &mut self,
        lease_id: &str,
        reason: &str,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let already_open: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM gce_reconciliation_holds
              WHERE lease_id = ?1 AND reason = ?2 AND cleared_wall_s IS NULL)",
            params![lease_id, reason],
            |r| r.get(0),
        )?;
        if !already_open {
            tx.execute(
                "INSERT INTO gce_reconciliation_holds(lease_id, reason, created_wall_s)
                 VALUES (?1, ?2, ?3)",
                params![lease_id, reason, wall_s],
            )?;
        }
        tx.execute(
            "UPDATE ledger_state SET reconciliation_pending = 1 WHERE id = 1",
            [],
        )?;
        tx.execute(
            "UPDATE gce_leases
                SET last_error = ?2,
                    absence_checks = 0,
                    first_absence_wall_s = NULL
              WHERE lease_id = ?1 AND state NOT IN ('SETTLED', 'VOIDED')",
            params![lease_id, reason],
        )?;
        append_audit_event(
            &tx,
            wall_s,
            "CRITICAL",
            &format!("GCE reconciliation hold on {lease_id}: {reason}"),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_gce_running(
        &mut self,
        lease_id: &str,
        numeric_instance_id: Option<&str>,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        if let Some(nid) = numeric_instance_id
            && (nid.is_empty() || !nid.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(StoreError::Domain(format!(
                "invalid numeric GCE instance ID '{nid}'"
            )));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(Option<i64>, Option<String>)> = tx
            .query_row(
                "SELECT stop_requested_wall_s, numeric_instance_id FROM gce_leases WHERE lease_id = ?1",
                params![lease_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((stop_at, existing_nid)) = row else {
            return Err(StoreError::LeaseNotFound(lease_id.into()));
        };
        if let (Some(cur), Some(obs)) = (existing_nid.as_deref(), numeric_instance_id)
            && cur != obs
        {
            return Err(StoreError::Domain(format!(
                "numeric GCE instance ID mismatch for {lease_id}: recorded {cur}, observed {obs}"
            )));
        }
        if stop_at.is_some() {
            // Respect permanent stop latch: only record numeric instance ID for verified delete.
            if let Some(nid) = numeric_instance_id {
                tx.execute(
                    "UPDATE gce_leases SET numeric_instance_id = COALESCE(numeric_instance_id, ?2) WHERE lease_id = ?1",
                    params![lease_id, nid],
                )?;
            }
            tx.commit()?;
            return Ok(());
        }
        tx.execute(
            "UPDATE gce_leases
                SET state = 'RUNNING',
                    numeric_instance_id = COALESCE(?2, numeric_instance_id),
                    started_wall_s = COALESCE(started_wall_s, ?3),
                    last_error = NULL
              WHERE lease_id = ?1 AND state IN ('STARTING', 'UNKNOWN')",
            params![lease_id, numeric_instance_id, wall_s],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_gce_stop_targets(
        &mut self,
        lease_ids: &[String],
        reason: &str,
        wall_s: i64,
    ) -> Result<(Vec<String>, Vec<i64>), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (affected, outbox_ids, _) = stop_gce_leases_in_tx(&tx, lease_ids, reason, wall_s)?;
        tx.commit()?;
        Ok((affected, outbox_ids))
    }

    pub fn record_gce_delete_attempt(
        &mut self,
        outbox_id: i64,
        status: &str,
        err: Option<&str>,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            "UPDATE gce_outbox
                SET status = ?2, attempts = attempts + 1, last_error = ?3, updated_wall_s = ?4
              WHERE outbox_id = ?1
                AND status <> 'ACKED'
                AND EXISTS (
                    SELECT 1 FROM gce_leases l
                     WHERE l.lease_id = gce_outbox.lease_id
                       AND l.state NOT IN ('SETTLED', 'VOIDED', 'RELEASE_CONFIRMED')
                )",
            params![outbox_id, status, err, wall_s],
        )?;
        Ok(())
    }

    pub fn record_gce_release_confirmed(
        &mut self,
        lease_id: &str,
        wall_s: i64,
        min_quiet_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, String, i64, Option<i64>, i64)> = tx
            .query_row(
                "SELECT state, create_outcome, absence_checks, last_create_attempt_wall_s, created_wall_s
                   FROM gce_leases WHERE lease_id = ?1",
                params![lease_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((state_s, outcome_s, absence_checks, last_attempt, created_wall_s)) = row else {
            return Err(StoreError::LeaseNotFound(lease_id.into()));
        };
        if matches!(state_s.as_str(), "SETTLED" | "VOIDED") {
            return Ok(());
        }
        if matches!(outcome_s.as_str(), "DISPATCHED" | "OPERATION_PENDING") {
            return Err(StoreError::Domain(format!(
                "cannot confirm GCE release for {lease_id} while create_outcome={outcome_s}"
            )));
        }
        if outcome_s == "AMBIGUOUS" {
            let since_attempt = wall_s.saturating_sub(last_attempt.unwrap_or(created_wall_s));
            let quiet = min_quiet_s.max(0);
            if absence_checks < 2 || since_attempt < quiet {
                return Err(StoreError::Domain(format!(
                    "cannot confirm GCE release for ambiguous create {lease_id}: absence_checks={absence_checks}, elapsed={since_attempt}s < {quiet}s"
                )));
            }
        }
        tx.execute(
            "UPDATE gce_leases
                SET state = 'RELEASE_CONFIRMED',
                    release_confirmed_wall_s = COALESCE(release_confirmed_wall_s, ?2),
                    last_error = NULL
              WHERE lease_id = ?1 AND state NOT IN ('SETTLED', 'VOIDED')",
            params![lease_id, wall_s],
        )?;
        tx.execute(
            "UPDATE gce_outbox SET status = 'ACKED', updated_wall_s = ?2
              WHERE lease_id = ?1
                AND effect_kind IN ('CREATE_INSTANCE', 'DELETE_INSTANCE')
                AND status <> 'ACKED'",
            params![lease_id, wall_s],
        )?;
        append_audit_event(
            &tx,
            wall_s,
            "INFO",
            &format!("GCE instance absence confirmed for {lease_id}"),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Settle a `RELEASE_CONFIRMED` GCE lease in one transaction:
    /// updates the SAME `gcp_spend_ledger` row (`RESERVED -> SETTLED`) and increments
    /// `owner_budgets.gcp_used_uusd` once. Overruns above reservation or ceiling still
    /// record honestly and trigger `reconciliation_pending = 1`.
    pub fn settle_gce_lease(
        &mut self,
        lease_id: &str,
        actual_cost_uusd: MicroUsd,
        wall_s: i64,
    ) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, String, String, i64, i64)> = tx
            .query_row(
                "SELECT state, owner_id, profile_id, spend_entry_id, reserved_uusd
                   FROM gce_leases WHERE lease_id = ?1",
                params![lease_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((state_s, owner_id, profile_id, spend_id, reserved_uusd)) = row else {
            return Err(StoreError::LeaseNotFound(lease_id.into()));
        };
        if state_s != "RELEASE_CONFIRMED" {
            return Ok(false);
        }
        let cost = actual_cost_uusd.0.max(0);
        tx.execute(
            "UPDATE gcp_spend_ledger
                SET state = 'SETTLED', settled_uusd = ?2, settled_wall_s = ?3
              WHERE entry_id = ?1 AND state = 'RESERVED'",
            params![spend_id, cost, wall_s],
        )?;
        tx.execute(
            "UPDATE owner_budgets SET gcp_used_uusd = gcp_used_uusd + ?1 WHERE owner_id = ?2",
            params![cost, owner_id],
        )?;
        tx.execute(
            "UPDATE gce_leases
                SET state = 'SETTLED', settled_uusd = ?2, settled_wall_s = ?3
              WHERE lease_id = ?1",
            params![lease_id, cost, wall_s],
        )?;

        let (monthly_settled, monthly_reserved, _) =
            local_gcp_spend_for_window(&tx, &profile_id, wall_s)?;
        let profile_total = monthly_settled.saturating_add(monthly_reserved);
        let overrun = cost > reserved_uusd || profile_total > 36_000_000;
        if overrun {
            let reason = format!(
                "GCE settlement overrun: actual={} reserved={} profile_total={}",
                MicroUsd(cost).format_usd(),
                MicroUsd(reserved_uusd).format_usd(),
                MicroUsd(profile_total).format_usd()
            );
            tx.execute(
                "INSERT INTO gce_reconciliation_holds(lease_id, reason, created_wall_s)
                 VALUES (?1, ?2, ?3)",
                params![lease_id, reason, wall_s],
            )?;
            tx.execute("UPDATE ledger_state SET reconciliation_pending = 1 WHERE id = 1", [])?;
            append_audit_event(
                &tx,
                wall_s,
                "CRITICAL",
                &format!(
                    "GCE settlement overrun on {lease_id}: actual={} reserved={} profile_total={}; reconciliation required",
                    MicroUsd(cost).format_usd(),
                    MicroUsd(reserved_uusd).format_usd(),
                    MicroUsd(profile_total).format_usd()
                ),
            )?;
        } else {
            append_audit_event(
                &tx,
                wall_s,
                "INFO",
                &format!(
                    "GCE lease {lease_id} settled at {} (reserved {})",
                    MicroUsd(cost).format_usd(),
                    MicroUsd(reserved_uusd).format_usd()
                ),
            )?;
        }
        tx.commit()?;
        Ok(overrun)
    }

    pub fn gce_leases(&self) -> Result<Vec<GceLeaseRecord>, StoreError> {
        let mut stmt = self
            .raw_connection()
            .prepare(&format!("{GCE_LEASE_SELECT} ORDER BY created_wall_s DESC"))?;
        let rows = stmt.query_map([], read_gce_lease_row)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(StoreError::from)
    }

    pub fn gce_lease(&self, lease_id: &str) -> Result<Option<GceLeaseRecord>, StoreError> {
        self.raw_connection()
            .query_row(
                &format!("{GCE_LEASE_SELECT} WHERE lease_id = ?1"),
                params![lease_id],
                read_gce_lease_row,
            )
            .optional()
            .map_err(StoreError::from)
    }

    pub fn pending_gce_outbox(&self, effect_kind: &str) -> Result<Vec<GceOutboxItem>, StoreError> {
        let mut stmt = self.raw_connection().prepare(
            "SELECT outbox_id, lease_id, effect_kind, request_uuid, status, attempts
               FROM gce_outbox
              WHERE effect_kind = ?1 AND status IN ('PENDING', 'FAILED')
              ORDER BY outbox_id ASC",
        )?;
        let rows = stmt.query_map(params![effect_kind], |r| {
            Ok(GceOutboxItem {
                outbox_id: r.get(0)?,
                lease_id: r.get(1)?,
                effect_kind: r.get(2)?,
                request_uuid: r.get(3)?,
                status: r.get(4)?,
                attempts: r.get(5)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(StoreError::from)
    }

    pub fn open_gce_work_count(&self) -> Result<usize, StoreError> {
        let count: i64 = self.raw_connection().query_row(
            "SELECT
                (SELECT COUNT(*) FROM gce_leases WHERE state NOT IN ('SETTLED', 'VOIDED')) +
                (SELECT COUNT(*) FROM gce_outbox WHERE effect_kind IN ('CREATE_INSTANCE', 'DELETE_INSTANCE') AND status IN ('PENDING', 'DISPATCHED', 'FAILED'))",
            [],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(count.max(0)).unwrap_or(usize::MAX))
    }

    pub fn gce_status_view(&self, now_wall_s: i64) -> Result<GceStatusView, StoreError> {
        let leases = self.gce_leases()?;
        let open_count = leases.iter().filter(|l| !l.state.is_terminal()).count();
        let mut stmt = self.raw_connection().prepare(
            "SELECT approval_id, profile_id, owner_id, spec_json, max_ttl_s, max_reservation_uusd,
                    expires_wall_s, consumed_by_lease_id
               FROM gce_approvals
              WHERE consumed_by_lease_id IS NULL
                AND revoked_wall_s IS NULL
                AND expires_wall_s > ?1
              ORDER BY created_wall_s DESC",
        )?;
        let rows = stmt.query_map(params![now_wall_s], |r| {
            let spec_s: String = r.get(3)?;
            let spec: GceBuildSpec = serde_json::from_str(&spec_s).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    3,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
            Ok(GceApprovalSummaryView {
                approval_id: r.get(0)?,
                profile_id: r.get(1)?,
                owner_id: r.get(2)?,
                project_id: spec.project_id,
                zone: spec.zone,
                machine_type: spec.machine_type,
                bundle_sha256: spec.bundle_sha256,
                bootstrap_sha256: spec.bootstrap_sha256,
                max_ttl_s: Seconds(u64::try_from(r.get::<_, i64>(4)?).unwrap_or(0)),
                max_reservation_uusd: MicroUsd(r.get(5)?),
                expires_wall_s: r.get(6)?,
                consumed_by_lease_id: r.get(7)?,
            })
        })?;
        let pending_gce_approvals = rows.collect::<Result<Vec<_>, _>>()?;
        Ok(GceStatusView {
            gce_leases: leases.into_iter().map(|l| l.to_view()).collect(),
            pending_gce_approvals,
            open_count,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MIGRATIONS, verify_and_apply_migrations};
    use rusqlite::Connection;
    use ultra_domain::{PHASE1_GCE_MACHINE_TYPE, verified_rev21_plan};

    const SUBJ: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn sample_spec() -> GceBuildSpec {
        GceBuildSpec {
            profile_id: "per".into(),
            owner_id: "RedOrca".into(),
            project_id: "my-ai-searcher-1681174227601".into(),
            zone: "us-central1-a".into(),
            machine_type: PHASE1_GCE_MACHINE_TYPE.into(),
            provisioning_model: GceProvisioningModel::Standard,
            disk_size_gb: 60,
            vm_image: "projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64".into(),
            service_account: "redorca-iso-builder@my-ai-searcher-1681174227601.iam.gserviceaccount.com".into(),
            network: "global/networks/default".into(),
            bootstrap_sha256: SHA_A.into(),
            bundle_gcs_uri: "gs://my-ai-searcher-1681174227601-batch-processing/redorca/bundles/b1.tar.gz".into(),
            bundle_generation: "1700000000001".into(),
            bundle_sha256: SHA_B.into(),
            output_gcs_prefix: "gs://my-ai-searcher-1681174227601-batch-processing/redorca/builds".into(),
            sleep_policy: SleepPolicy::StopOnSleep,
        }
    }

    fn seed_verified_per(w: &mut LedgerWriter) {
        w.conn
            .execute(
                "UPDATE accounts SET verified_subject_id = ?1 WHERE profile_id = 'per'",
                params![SUBJ],
            )
            .unwrap();
    }

    fn admit_one(w: &mut LedgerWriter, now: i64, suffix: &str) -> String {
        let spec = sample_spec();
        let app_id = format!("gce-app-{suffix}");
        w.issue_gce_approval(&NewGceApproval {
            approval_id: app_id.clone(),
            profile_id: "per".into(),
            verified_subject_id: SUBJ.into(),
            owner_id: "RedOrca".into(),
            spec: spec.clone(),
            max_ttl_s: Seconds(3_600),
            max_reservation_uusd: MicroUsd(350_000),
            created_wall_s: now,
            expires_wall_s: now + 900,
            human_auth_nonce: format!("nonce-{suffix}"),
            canonical_request_sha256: SHA_A.into(),
        })
        .unwrap();
        let out = w
            .admit_gce_lease(
                &AdmissionPolicy::default(),
                &GceAdmissionRequest {
                    idempotency_key: format!("idem-{suffix}"),
                    approval_id: app_id,
                    build_id: format!("build-{suffix}"),
                    spec,
                    ttl_s: Seconds(3_600),
                    tail_s: None,
                    wall_s: now,
                    monotonic_ns: 0,
                },
            )
            .unwrap();
        assert!(out.decision.allowed, "{:?}", out.decision.reasons);
        out.lease_id.unwrap()
    }

    #[test]
    fn migration_0008_transfers_redorca_budget_on_populated_v7_db() {
        let mut conn = Connection::open_in_memory().unwrap();
        for mig in &MIGRATIONS[..7] {
            conn.execute_batch(mig.sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migrations(version, name, sha256, applied_wall_s) VALUES (?1, ?2, ?3, 1)",
                params![mig.version, mig.name, crate::migrations::sha256_hex(mig.sql)],
            )
            .unwrap();
        }
        // Seed pre-0008 13-owner budgets ($7.50 mag-collector, $6.50 interior-architect, total $36.00).
        let old_plan = verified_rev21_plan();
        for o in old_plan.owners.iter().filter(|o| o.owner_id != "RedOrca") {
            let gcp = match o.owner_id.as_str() {
                "mag-collector" => 7_500_000,
                "interior-architect" => 6_500_000,
                _ => o.gcp_uusd.0,
            };
            conn.execute(
                "INSERT INTO owner_budgets(owner_id, colab_limit_mcu, colab_used_mcu, gcp_limit_uusd, gcp_used_uusd, flow_video_limit, flow_video_used, flow_music_limit, flow_music_used)
                 VALUES (?1, ?2, 0, ?3, 0, ?4, 0, ?5, 0)",
                params![o.owner_id, o.colab_mcu.0, gcp, o.flow_video.0, o.flow_music.0],
            )
            .unwrap();
        }
        verify_and_apply_migrations(&mut conn, 100).unwrap();

        let total: i64 = conn
            .query_row("SELECT SUM(gcp_limit_uusd) FROM owner_budgets", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total, 36_000_000);
        let red: i64 = conn
            .query_row("SELECT gcp_limit_uusd FROM owner_budgets WHERE owner_id='RedOrca'", [], |r| r.get(0))
            .unwrap();
        let mag: i64 = conn
            .query_row("SELECT gcp_limit_uusd FROM owner_budgets WHERE owner_id='mag-collector'", [], |r| r.get(0))
            .unwrap();
        let ia: i64 = conn
            .query_row("SELECT gcp_limit_uusd FROM owner_budgets WHERE owner_id='interior-architect'", [], |r| r.get(0))
            .unwrap();
        assert_eq!((red, mag, ia), (3_000_000, 6_000_000, 5_000_000));
    }

    #[test]
    fn migration_0008_aborts_on_missing_or_insufficient_donors_and_open_reservations() {
        fn build_v7(mag_limit: i64, mag_used: i64, ia_present: bool, mag_reserved: i64) -> Connection {
            let conn = Connection::open_in_memory().unwrap();
            for mig in &MIGRATIONS[..7] {
                conn.execute_batch(mig.sql).unwrap();
                conn.execute(
                    "INSERT INTO schema_migrations(version, name, sha256, applied_wall_s) VALUES (?1, ?2, ?3, 1)",
                    params![mig.version, mig.name, crate::migrations::sha256_hex(mig.sql)],
                )
                .unwrap();
            }
            let old_plan = verified_rev21_plan();
            for o in old_plan.owners.iter().filter(|o| o.owner_id != "RedOrca") {
                if o.owner_id == "interior-architect" && !ia_present {
                    continue;
                }
                let (gcp_lim, gcp_used) = match o.owner_id.as_str() {
                    "mag-collector" => (mag_limit, mag_used),
                    "interior-architect" => (6_500_000, 0),
                    _ => (o.gcp_uusd.0, 0),
                };
                conn.execute(
                    "INSERT INTO owner_budgets(owner_id, colab_limit_mcu, colab_used_mcu, gcp_limit_uusd, gcp_used_uusd, flow_video_limit, flow_video_used, flow_music_limit, flow_music_used)
                     VALUES (?1, ?2, 0, ?3, ?4, ?5, 0, ?6, 0)",
                    params![o.owner_id, o.colab_mcu.0, gcp_lim, gcp_used, o.flow_video.0, o.flow_music.0],
                )
                .unwrap();
            }
            if mag_reserved > 0 {
                conn.execute(
                    "INSERT INTO gcp_spend_ledger(idempotency_key, owner_id, project_id, route, reserved_uusd, state, created_wall_s, profile_id)
                     VALUES ('r1', 'mag-collector', 'p', 'r', ?1, 'RESERVED', 100, 'per')",
                    params![mag_reserved],
                )
                .unwrap();
            }
            conn
        }

        // Missing second donor -> abort cleanly.
        let mut c_missing = build_v7(7_500_000, 0, false, 0);
        assert!(verify_and_apply_migrations(&mut c_missing, 100).is_err());

        // Donor used $6.20 of $7.50 -> only $1.30 left -> abort cleanly.
        let mut c_used = build_v7(7_500_000, 6_200_000, true, 0);
        assert!(verify_and_apply_migrations(&mut c_used, 100).is_err());

        // Donor has $6.20 in open reservation -> only $1.30 uncommitted -> abort cleanly.
        let mut c_res = build_v7(7_500_000, 0, true, 6_200_000);
        assert!(verify_and_apply_migrations(&mut c_res, 100).is_err());

        // Exactly $1.50 left -> succeeds and conserves $36.00.
        let mut c_exact = build_v7(7_500_000, 5_000_000, true, 1_000_000);
        verify_and_apply_migrations(&mut c_exact, 100).unwrap();
        let sum: i64 = c_exact
            .query_row("SELECT SUM(gcp_limit_uusd) FROM owner_budgets", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sum, 36_000_000);
    }

    #[test]
    fn single_row_settlement_avoids_double_count_and_overrun_triggers_reconciliation() {
        let mut w = LedgerWriter::open_in_memory(1_797_000_000).unwrap();
        seed_verified_per(&mut w);
        let lid = admit_one(&mut w, 1_797_000_000, "1");
        assert!(w.begin_gce_create_send(&lid, 1_797_000_005, 0).unwrap().is_some());
        w.record_gce_create_op_succeeded(&lid, 1_797_000_008).unwrap();
        w.record_gce_running(&lid, Some("123456"), 1_797_000_010).unwrap();
        w.record_gce_stop_targets(&[lid.clone()], "done", 1_797_000_100).unwrap();
        w.record_gce_release_confirmed(&lid, 1_797_000_120, 60).unwrap();
        let overrun = w.settle_gce_lease(&lid, MicroUsd(250_000), 1_797_000_130).unwrap();
        assert!(!overrun);
        assert_eq!(w.open_gce_work_count().unwrap(), 0);

        let ledger_rows: i64 = w.raw_connection().query_row("SELECT COUNT(*) FROM gcp_spend_ledger", [], |r| r.get(0)).unwrap();
        let settled_sum: i64 = w.raw_connection().query_row("SELECT SUM(settled_uusd) FROM gcp_spend_ledger WHERE state='SETTLED'", [], |r| r.get(0)).unwrap();
        let owner_used: i64 = w.raw_connection().query_row("SELECT gcp_used_uusd FROM owner_budgets WHERE owner_id='RedOrca'", [], |r| r.get(0)).unwrap();
        assert_eq!(ledger_rows, 1);
        assert_eq!(settled_sum, 250_000);
        assert_eq!(owner_used, 250_000);

        // Overrun on second build (4h later so trailing-hour clears) sets reconciliation_pending=1
        // AND records an independent gce_reconciliation_holds row.
        let lid2 = admit_one(&mut w, 1_797_014_400, "2");
        assert!(w.begin_gce_create_send(&lid2, 1_797_014_405, 0).unwrap().is_some());
        w.record_gce_create_op_succeeded(&lid2, 1_797_014_408).unwrap();
        w.record_gce_stop_targets(&[lid2.clone()], "over", 1_797_014_410).unwrap();
        w.record_gce_release_confirmed(&lid2, 1_797_014_420, 60).unwrap();
        assert!(w.settle_gce_lease(&lid2, MicroUsd(400_000), 1_797_014_430).unwrap());
        assert_eq!(w.open_gce_work_count().unwrap(), 0);
        let recon: i64 = w.raw_connection().query_row("SELECT reconciliation_pending FROM ledger_state WHERE id=1", [], |r| r.get(0)).unwrap();
        let holds: i64 = w.raw_connection().query_row("SELECT COUNT(*) FROM gce_reconciliation_holds WHERE cleared_wall_s IS NULL", [], |r| r.get(0)).unwrap();
        assert_eq!((recon, holds), (1, 1));

        // Manual clear after leases are settled clears the GCE hold cleanly.
        w.clear_reconciliation_flag(1_797_014_500, "verified invoice").unwrap();
        let holds_after: i64 = w.raw_connection().query_row("SELECT COUNT(*) FROM gce_reconciliation_holds WHERE cleared_wall_s IS NULL", [], |r| r.get(0)).unwrap();
        assert_eq!(holds_after, 0);
    }

    #[test]
    fn unsent_stop_and_definite_refusal_void_and_cancel_reservation() {
        let mut w = LedgerWriter::open_in_memory(1_797_000_000).unwrap();
        seed_verified_per(&mut w);
        let lid = admit_one(&mut w, 1_797_000_000, "unsent");
        let rec = w.record_stop_selected("gce-stop-k1", &[lid.clone()], "cancel", 1_797_000_001).unwrap();
        assert_eq!(rec.affected, vec![lid.clone()]);
        assert_eq!(rec.voided, vec![lid.clone()]);
        assert_eq!(w.gce_lease(&lid).unwrap().unwrap().state, GceLeaseState::Voided);
        // Replay with same key returns identical StopRecord; unknown ID is refused.
        let replay = w.record_stop_selected("gce-stop-k1", &[lid.clone()], "cancel", 1_797_000_002).unwrap();
        assert_eq!(replay, rec);
        assert!(w.record_stop_selected("gce-stop-bad", &["gce-missing".into()], "x", 1_797_000_003).is_err());

        let state: String = w.raw_connection().query_row("SELECT state FROM gcp_spend_ledger", [], |r| r.get(0)).unwrap();
        assert_eq!(state, "CANCELLED");

        let lid2 = admit_one(&mut w, 1_797_000_010, "refused");
        assert!(w.begin_gce_create_send(&lid2, 1_797_000_011, 0).unwrap().is_some());
        w.record_gce_create_refusal(&lid2, "QUOTA_EXCEEDED", 1_797_000_012).unwrap();
        assert_eq!(w.gce_lease(&lid2).unwrap().unwrap().state, GceLeaseState::Voided);
    }

    #[test]
    fn release_confirmation_trigger_blocks_dispatched_and_pending_creates() {
        let mut w = LedgerWriter::open_in_memory(1_797_000_000).unwrap();
        seed_verified_per(&mut w);
        let lid = admit_one(&mut w, 1_797_000_000, "p01");
        assert!(w.begin_gce_create_send(&lid, 1_797_000_005, 0).unwrap().is_some());
        w.record_gce_stop_targets(&[lid.clone()], "stop early", 1_797_000_006).unwrap();
        assert!(w.record_gce_release_confirmed(&lid, 1_797_000_007, 60).is_err());

        w.record_gce_create_accepted(&lid, "op-99", 1_797_000_008).unwrap();
        assert!(w.record_gce_release_confirmed(&lid, 1_797_000_009, 60).is_err());

        // Definite refusal while STOP_REQUESTED cancels reservation & acks both outbox rows.
        w.record_gce_create_refusal(&lid, "ZONE_RESOURCE_POOL_EXHAUSTED", 1_797_000_010).unwrap();
        assert_eq!(w.gce_lease(&lid).unwrap().unwrap().state, GceLeaseState::Voided);
        assert_eq!(w.open_gce_work_count().unwrap(), 0);
    }

    #[test]
    fn duplicate_build_id_and_billing_windows_are_enforced() {
        let mut w = LedgerWriter::open_in_memory(1_797_000_000).unwrap();
        seed_verified_per(&mut w);
        let lid = admit_one(&mut w, 1_797_000_000, "dup");
        w.record_gce_stop_targets(&[lid], "done", 1_797_000_001).unwrap();

        // Duplicate build_id is rejected even after first lease is VOIDED.
        let spec = sample_spec();
        w.issue_gce_approval(&NewGceApproval {
            approval_id: "gce-app-dup2".into(),
            profile_id: "per".into(),
            verified_subject_id: SUBJ.into(),
            owner_id: "RedOrca".into(),
            spec: spec.clone(),
            max_ttl_s: Seconds(3_600),
            max_reservation_uusd: MicroUsd(350_000),
            created_wall_s: 1_797_000_005,
            expires_wall_s: 1_797_000_900,
            human_auth_nonce: "nonce-dup2".into(),
            canonical_request_sha256: SHA_A.into(),
        })
        .unwrap();
        let dup_out = w
            .admit_gce_lease(
                &AdmissionPolicy::default(),
                &GceAdmissionRequest {
                    idempotency_key: "idem-dup2".into(),
                    approval_id: "gce-app-dup2".into(),
                    build_id: "build-dup".into(),
                    spec: spec.clone(),
                    ttl_s: Seconds(3_600),
                    tail_s: None,
                    wall_s: 1_797_000_005,
                    monotonic_ns: 0,
                },
            )
            .unwrap();
        assert!(!dup_out.decision.allowed);
        assert!(dup_out.decision.reasons.iter().any(|r| matches!(
            r,
            GceAdmissionBlockReason::DuplicateBuildDestination { .. }
        )));

        // Prior-month settled spend is excluded from monthly window, while cached current-month
        // BigQuery billing gross_uusd and hourly_gross_uusd are included.
        let prev_month_s = utc_month_start_wall_s(1_797_000_000) - 86_400;
        w.raw_connection()
            .execute(
                "INSERT INTO gcp_spend_ledger(idempotency_key, owner_id, project_id, route, reserved_uusd, settled_uusd, state, created_wall_s, settled_wall_s, profile_id)
                 VALUES ('old-1', 'RedOrca', 'p', 'r', 35000000, 35000000, 'SETTLED', ?1, ?1, 'per')",
                params![prev_month_s],
            )
            .unwrap();
        let (m_settled, _, _) = local_gcp_spend_for_window(w.raw_connection(), "per", 1_797_000_000).unwrap();
        assert_eq!(m_settled, 0);

        let inv = utc_invoice_month(1_797_000_000);
        let bq = serde_json::json!({
            "observed_wall_s": 1_797_000_000,
            "invoice_month": inv,
            "latest_export_time": null,
            "gross_uusd": 35_800_000,
            "credits_uusd": 0,
            "net_uusd": 35_800_000,
            "hourly_gross_uusd": 0,
            "source_label": "BigQuery REST",
            "top_services": [],
            "error": null
        })
        .to_string();
        w.raw_connection()
            .execute(
                "INSERT OR REPLACE INTO live_telemetry_cache(source_key, observed_wall_s, ok, payload_json)
                 VALUES ('gcp_billing', 1797000000, 1, ?1)",
                params![bq],
            )
            .unwrap();
        let blocked = w
            .admit_gce_lease(
                &AdmissionPolicy::default(),
                &GceAdmissionRequest {
                    idempotency_key: "idem-bq-block".into(),
                    approval_id: "gce-app-dup2".into(),
                    build_id: "build-fresh-bq".into(),
                    spec,
                    ttl_s: Seconds(3_600),
                    tail_s: None,
                    wall_s: 1_797_000_005,
                    monotonic_ns: 0,
                },
            )
            .unwrap();
        assert!(!blocked.decision.allowed);
        assert!(blocked.decision.projected_monthly_uusd.0 >= 36_141_250);
    }

    #[test]
    fn migration_0008_rejects_both_donors_missing_wrong_total_and_enforces_monthly_ceiling() {
        fn open_v7_with_rows(rows: &[(&str, i64)]) -> Connection {
            let conn = Connection::open_in_memory().unwrap();
            for mig in &MIGRATIONS[..7] {
                conn.execute_batch(mig.sql).unwrap();
                conn.execute(
                    "INSERT INTO schema_migrations(version, name, sha256, applied_wall_s) VALUES (?1, ?2, ?3, 1)",
                    params![mig.version, mig.name, crate::migrations::sha256_hex(mig.sql)],
                )
                .unwrap();
            }
            for (owner, gcp) in rows {
                conn.execute(
                    "INSERT INTO owner_budgets(owner_id, colab_limit_mcu, colab_used_mcu, gcp_limit_uusd, gcp_used_uusd, flow_video_limit, flow_video_used, flow_music_limit, flow_music_used)
                     VALUES (?1, 0, 0, ?2, 0, 0, 0, 0, 0)",
                    params![owner, gcp],
                )
                .unwrap();
            }
            conn
        }

        // Both donors missing on a populated DB -> abort cleanly.
        let mut c_both_missing = open_v7_with_rows(&[("ultra-cockpit", 22_000_000)]);
        assert!(verify_and_apply_migrations(&mut c_both_missing, 100).is_err());

        // Populated DB with wrong $37.00 initial total -> abort cleanly.
        let old_plan = verified_rev21_plan();
        let mut wrong_rows: Vec<(String, i64)> = old_plan
            .owners
            .iter()
            .filter(|o| o.owner_id != "RedOrca")
            .map(|o| {
                let gcp = match o.owner_id.as_str() {
                    "mag-collector" => 8_500_000, // +$1.00 -> $37.00 total
                    "interior-architect" => 6_500_000,
                    _ => o.gcp_uusd.0,
                };
                (o.owner_id.clone(), gcp)
            })
            .collect();
        let wrong_refs: Vec<(&str, i64)> =
            wrong_rows.iter_mut().map(|(k, v)| (k.as_str(), *v)).collect();
        let mut c_wrong_total = open_v7_with_rows(&wrong_refs);
        assert!(verify_and_apply_migrations(&mut c_wrong_total, 100).is_err());

        // Monthly ceiling trigger: $36.00 prior-month settled allows new month, same-month blocks.
        let w = LedgerWriter::open_in_memory(1_797_000_000).unwrap();
        let prev_month_s = utc_month_start_wall_s(1_797_000_000) - 86_400;
        w.raw_connection()
            .execute(
                "INSERT INTO gcp_spend_ledger(idempotency_key, owner_id, project_id, route, reserved_uusd, settled_uusd, state, created_wall_s, settled_wall_s, profile_id)
                 VALUES ('prev-cap', 'RedOrca', 'p', 'r', 36000000, 36000000, 'SETTLED', ?1, ?1, 'per')",
                params![prev_month_s],
            )
            .unwrap();
        w.raw_connection()
            .execute(
                "INSERT INTO gcp_spend_ledger(idempotency_key, owner_id, project_id, route, reserved_uusd, state, created_wall_s, profile_id)
                 VALUES ('cur-ok', 'RedOrca', 'p', 'r', 350000, 'RESERVED', 1797000000, 'per')",
                [],
            )
            .unwrap();
        assert!(
            w.raw_connection()
                .execute(
                    "INSERT INTO gcp_spend_ledger(idempotency_key, owner_id, project_id, route, reserved_uusd, state, created_wall_s, profile_id)
                     VALUES ('cur-over', 'RedOrca', 'p', 'r', 36000000, 'RESERVED', 1797000000, 'per')",
                    [],
                )
                .is_err()
        );
    }

    #[test]
    fn ambiguous_settlement_acks_both_outbox_rows_and_blocks_stale_retries_and_starting_hold_clear() {
        let mut w = LedgerWriter::open_in_memory(1_797_000_000).unwrap();
        seed_verified_per(&mut w);
        let lid = admit_one(&mut w, 1_797_000_000, "amb-outbox");
        assert!(w.begin_gce_create_send(&lid, 1_797_000_005, 0).unwrap().is_some());
        // Ownership hold while STARTING must block clear_reconciliation_flag.
        w.record_gce_reconciliation_hold(&lid, "foreign VM collision", 1_797_000_006)
            .unwrap();
        assert!(w.clear_reconciliation_flag(1_797_000_007, "manual").is_err());

        w.record_gce_create_ambiguous(&lid, "HTTP 500", 1_797_000_010)
            .unwrap();
        let (_, del_oids) = w
            .record_gce_stop_targets(&[lid.clone()], "stop", 1_797_000_012)
            .unwrap();
        let del_oid = del_oids[0];

        // Ambiguous release refused until 2 absence checks + quiet period elapse.
        assert!(w.record_gce_release_confirmed(&lid, 1_797_000_020, 60).is_err());
        w.record_gce_absence_observation(&lid, 1_797_000_020).unwrap();
        assert!(w.record_gce_release_confirmed(&lid, 1_797_000_075, 60).is_err());
        w.record_gce_absence_observation(&lid, 1_797_000_075).unwrap();
        assert!(w.record_gce_release_confirmed(&lid, 1_797_000_050, 60).is_err());

        // Succeeds after 2 checks + quiet window, acking BOTH CREATE and DELETE outbox rows.
        w.record_gce_release_confirmed(&lid, 1_797_000_080, 60).unwrap();
        w.settle_gce_lease(&lid, MicroUsd(5_250), 1_797_000_085).unwrap();
        assert_eq!(w.open_gce_work_count().unwrap(), 0);

        // Stale delete retry after ACKED is ignored by store guard AND blocked by SQL trigger.
        w.record_gce_delete_attempt(del_oid, "FAILED", Some("late"), 1_797_000_090)
            .unwrap();
        let status: String = w
            .raw_connection()
            .query_row(
                "SELECT status FROM gce_outbox WHERE outbox_id = ?1",
                params![del_oid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "ACKED");
        assert!(
            w.raw_connection()
                .execute(
                    "UPDATE gce_outbox SET status = 'FAILED' WHERE outbox_id = ?1",
                    params![del_oid],
                )
                .is_err()
        );
    }

    #[test]
    fn build_id_rejects_periods_and_begin_send_enforces_monotonic_deadline_and_clamp() {
        assert!(!is_valid_build_id("build.1"));
        assert!(!is_valid_build_id("Build-1"));
        assert!(!is_valid_build_id("-build"));
        assert!(is_valid_build_id("build-1_ok"));

        let mut w = LedgerWriter::open_in_memory(1_797_000_000).unwrap();
        seed_verified_per(&mut w);

        // Wall clock has 3600s remaining, monotonic clock has only 100s remaining -> clamps to 100s.
        let lid1 = admit_one(&mut w, 1_797_000_000, "mono1");
        let eff = w
            .begin_gce_create_send(&lid1, 1_797_000_000, 3_500_000_000_000)
            .unwrap()
            .unwrap();
        assert_eq!(eff, 100);

        // Wall clock has 3600s remaining, monotonic clock has only 20s (<30s) -> voided!
        let mut w2 = LedgerWriter::open_in_memory(1_797_000_010).unwrap();
        seed_verified_per(&mut w2);
        let lid2 = admit_one(&mut w2, 1_797_000_010, "mono2");
        assert!(
            w2.begin_gce_create_send(&lid2, 1_797_000_010, 3_580_000_000_000)
                .unwrap()
                .is_none()
        );
        assert_eq!(w2.gce_lease(&lid2).unwrap().unwrap().state, GceLeaseState::Voided);
        assert_eq!(
            w2.raw_connection()
                .query_row(
                    "SELECT COUNT(*) FROM gce_outbox WHERE lease_id = ?1 AND status <> 'ACKED'",
                    params![lid2],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap(),
            0
        );
    }

    #[test]
    fn operation_pending_cannot_regress_to_ambiguous() {
        let mut w = LedgerWriter::open_in_memory(1_797_000_000).unwrap();
        seed_verified_per(&mut w);
        let lid = admit_one(&mut w, 1_797_000_000, "op-pend");
        assert!(w.begin_gce_create_send(&lid, 1_797_000_002, 0).unwrap().is_some());
        assert!(w.record_gce_create_accepted(&lid, " ", 1_797_000_003).is_err());
        w.record_gce_create_accepted(&lid, "op-123", 1_797_000_004).unwrap();
        w.record_gce_stop_targets(&[lid.clone()], "stop", 1_797_000_005).unwrap();

        // Late empty op lookup MUST be a no-op and preserve OPERATION_PENDING + op-123.
        w.record_gce_create_ambiguous(&lid, "late empty list", 1_797_000_010)
            .unwrap();
        let rec = w.gce_lease(&lid).unwrap().unwrap();
        assert_eq!(rec.create_outcome, GceCreateOutcome::OperationPending);
        assert_eq!(rec.create_operation_name.as_deref(), Some("op-123"));
        assert!(w.record_gce_release_confirmed(&lid, 1_797_000_120, 60).is_err());

        // Direct SQL regression MUST fail on the gce_leases_guard trigger.
        assert!(
            w.raw_connection()
                .execute(
                    "UPDATE gce_leases SET create_outcome = 'AMBIGUOUS' WHERE lease_id = ?1",
                    params![lid],
                )
                .is_err()
        );
        // Invalid numeric ID on record_gce_running MUST fail.
        assert!(w.record_gce_running(&lid, Some("not-digits"), 1_797_000_015).is_err());
    }

    #[test]
    fn migration_0008_validates_existing_redorca_total_and_preserves_valid_36() {
        fn open_v7_with_rows(rows: &[(&str, i64)]) -> Connection {
            let conn = Connection::open_in_memory().unwrap();
            for mig in &MIGRATIONS[..7] {
                conn.execute_batch(mig.sql).unwrap();
                conn.execute(
                    "INSERT INTO schema_migrations(version, name, sha256, applied_wall_s) VALUES (?1, ?2, ?3, 1)",
                    params![mig.version, mig.name, crate::migrations::sha256_hex(mig.sql)],
                )
                .unwrap();
            }
            for (owner, gcp) in rows {
                conn.execute(
                    "INSERT INTO owner_budgets(owner_id, colab_limit_mcu, colab_used_mcu, gcp_limit_uusd, gcp_used_uusd, flow_video_limit, flow_video_used, flow_music_limit, flow_music_used)
                     VALUES (?1, 0, 0, ?2, 0, 0, 0, 0, 0)",
                    params![owner, gcp],
                )
                .unwrap();
            }
            conn
        }

        // Existing RedOrca row summing to $37.00 -> MUST abort cleanly.
        let mut c_bad = open_v7_with_rows(&[
            ("mag-collector", 7_500_000),
            ("interior-architect", 6_500_000),
            ("ultra-cockpit", 22_000_000),
            ("RedOrca", 1_000_000),
        ]);
        assert!(verify_and_apply_migrations(&mut c_bad, 100).is_err());

        // Existing RedOrca row summing to $36.00 -> passes without deducting donors again.
        let mut c_ok = open_v7_with_rows(&[
            ("mag-collector", 6_000_000),
            ("interior-architect", 5_000_000),
            ("ultra-cockpit", 22_000_000),
            ("RedOrca", 3_000_000),
        ]);
        verify_and_apply_migrations(&mut c_ok, 100).unwrap();
        let mag: i64 = c_ok
            .query_row("SELECT gcp_limit_uusd FROM owner_budgets WHERE owner_id='mag-collector'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mag, 6_000_000);
    }

    #[test]
    fn owner_budget_renews_across_utc_month_boundary_while_keeping_open_reservations() {
        let mut w = LedgerWriter::open_in_memory(1_797_897_600).unwrap(); // 2026-12-22T00:00:00Z
        seed_verified_per(&mut w);
        let dec_wall = 1_797_897_600_i64;
        let jan_wall = 1_799_107_200_i64; // 2027-01-05T00:00:00Z

        // Exhaust RedOrca's $3.00 in December via a settled row.
        w.raw_connection()
            .execute(
                "INSERT INTO gcp_spend_ledger(idempotency_key, owner_id, project_id, route, reserved_uusd, settled_uusd, state, created_wall_s, settled_wall_s, profile_id)
                 VALUES ('dec-exhaust', 'RedOrca', 'p', 'r', 3000000, 3000000, 'SETTLED', ?1, ?1, 'per')",
                params![dec_wall],
            )
            .unwrap();
        let spec = sample_spec();
        w.issue_gce_approval(&NewGceApproval {
            approval_id: "app-dec".into(),
            profile_id: "per".into(),
            verified_subject_id: SUBJ.into(),
            owner_id: "RedOrca".into(),
            spec: spec.clone(),
            max_ttl_s: Seconds(3_600),
            max_reservation_uusd: MicroUsd(350_000),
            created_wall_s: dec_wall,
            expires_wall_s: jan_wall + 86_400,
            human_auth_nonce: "nonce-dec".into(),
            canonical_request_sha256: SHA_A.into(),
        })
        .unwrap();
        let dec_out = w
            .admit_gce_lease(
                &AdmissionPolicy::default(),
                &GceAdmissionRequest {
                    idempotency_key: "idem-dec".into(),
                    approval_id: "app-dec".into(),
                    build_id: "build-dec".into(),
                    spec: spec.clone(),
                    ttl_s: Seconds(3_600),
                    tail_s: None,
                    wall_s: dec_wall,
                    monotonic_ns: 0,
                },
            )
            .unwrap();
        assert!(!dec_out.decision.allowed);
        assert!(dec_out.decision.reasons.iter().any(|r| matches!(
            r,
            GceAdmissionBlockReason::GcpPolicy(ultra_domain::admission::GcpBlockReason::OwnerBudgetExceeded { .. })
        )));

        // Snapshot in January resets RedOrca's displayed gcp_used_uusd to 0.
        let jan_snap = crate::snapshot::read_snapshot_from_conn(
            w.raw_connection(),
            1,
            jan_wall,
            true,
            ultra_contract::DoctorReport {
                checked_wall_s: jan_wall,
                all_passed: true,
                mac_loopback_ok: true,
                checks: vec![],
            },
            std::time::Instant::now(),
        )
        .unwrap();
        let red_view = jan_snap.owners.iter().find(|o| o.owner_id == "RedOrca").unwrap();
        assert_eq!(red_view.gcp_used_uusd, MicroUsd::ZERO);

        // Open December RESERVED row of $2.80 MUST still deduct from January remaining ($0.20 < $0.34125).
        w.raw_connection()
            .execute(
                "INSERT INTO gcp_spend_ledger(idempotency_key, owner_id, project_id, route, reserved_uusd, state, created_wall_s, profile_id)
                 VALUES ('dec-open-res', 'RedOrca', 'p', 'r', 2800000, 'RESERVED', ?1, 'per')",
                params![dec_wall],
            )
            .unwrap();
        let jan_blocked = w
            .admit_gce_lease(
                &AdmissionPolicy::default(),
                &GceAdmissionRequest {
                    idempotency_key: "idem-jan-res".into(),
                    approval_id: "app-dec".into(),
                    build_id: "build-jan-res".into(),
                    spec: spec.clone(),
                    ttl_s: Seconds(3_600),
                    tail_s: None,
                    wall_s: jan_wall,
                    monotonic_ns: 0,
                },
            )
            .unwrap();
        assert!(!jan_blocked.decision.allowed);

        // Cancel that open reservation -> January admission now succeeds!
        w.raw_connection()
            .execute(
                "UPDATE gcp_spend_ledger SET state = 'CANCELLED', settled_wall_s = ?1 WHERE idempotency_key = 'dec-open-res'",
                params![jan_wall],
            )
            .unwrap();
        let jan_ok = w
            .admit_gce_lease(
                &AdmissionPolicy::default(),
                &GceAdmissionRequest {
                    idempotency_key: "idem-jan-ok".into(),
                    approval_id: "app-dec".into(),
                    build_id: "build-jan-ok".into(),
                    spec,
                    ttl_s: Seconds(3_600),
                    tail_s: None,
                    wall_s: jan_wall,
                    monotonic_ns: 0,
                },
            )
            .unwrap();
        assert!(jan_ok.decision.allowed, "{:?}", jan_ok.decision.reasons);
    }
}
