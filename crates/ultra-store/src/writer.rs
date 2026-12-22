use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use ultra_contract::{
    AccountAgyStatusView, AccountProfileView, AgyQuotaView, DEFAULT_PROFILE_ID, GateStatus,
    KillOutcome,
};
use ultra_domain::{
    Accelerator, AdmissionInput, AdmissionPolicy, BenchReceipt, DataTier, HardwareSpecKey,
    LeaseState, MicroUsd, MilliCu, Provenance, Seconds, TaintLabel, admission::ActiveLeaseSummary,
    admission::evaluate_admission, can_transition_to_voided, can_transition_with_latch,
};

use crate::{
    NewOutboxEffect, OutboxStatus, PendingOutboxItem, StoreError, append_audit_event,
    enqueue_effect, mark_effect_status,
    migrations::{migrate, stored_ledger_kind},
    monitor::{auth_key, parse_auth_key},
};

/// Result of attributing a live `agy usage --json` sample to an enrolled profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyAttributionOutcome {
    /// Attributed to this profile (matched by verified email digest or explicit active tag).
    Matched {
        profile_id: String,
        auto_switched: bool,
    },
    /// Signed-in email digest is known, but one or more enabled accounts have not yet recorded
    /// their verified email digest. Fail closed until account identity checks complete.
    AwaitingAccountIdentity,
    /// Signed-in email digest does not match any enrolled account's verified email digest.
    UnmatchedAccount,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode {
    CreateOrOpen,
    ExistingOnly,
}

/// Permanent kind of a ledger, stored in `ledger_state.ledger_kind`.
///
/// Only a simulation ledger accepts the unverified admission and lease paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerKind {
    Production,
    Simulation,
}

impl LedgerKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Production => "production",
            Self::Simulation => "simulation",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "production" => Some(Self::Production),
            "simulation" => Some(Self::Simulation),
            _ => None,
        }
    }
}

impl std::fmt::Display for LedgerKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Placeholder subject for a simulation account that has no recorded Colab check.
fn simulation_subject_id(profile_id: &str) -> String {
    hex::encode(Sha256::digest(
        format!("ultra-cockpit:simulation:{profile_id}").as_bytes(),
    ))
}

const MIN_SQLITE_VERSION_NUMBER: i32 = 3_051_003;

/// Refuse SQLite versions older than 3.51.3 (which carries the WAL-reset corruption fix).
fn ensure_safe_sqlite_version() -> Result<(), StoreError> {
    let found = rusqlite::version_number();
    if found < MIN_SQLITE_VERSION_NUMBER {
        return Err(StoreError::Domain(format!(
            "SQLite version {} ({found}) is older than required minimum 3.51.3 ({MIN_SQLITE_VERSION_NUMBER})",
            rusqlite::version()
        )));
    }
    Ok(())
}

/// Exclusive single-writer handle for `cockpit.db` (owned strictly by `ultra-daemon` or offline init/tests).
pub struct LedgerWriter {
    pub(crate) conn: Connection,
    path: Option<PathBuf>,
    schema_version: i64,
    ledger_kind: LedgerKind,
}

impl LedgerWriter {
    /// Open a production ledger file.
    pub fn open_file(
        path: impl AsRef<Path>,
        mode: OpenMode,
        now_wall_s: i64,
    ) -> Result<Self, StoreError> {
        Self::open_file_with_kind(path, mode, LedgerKind::Production, now_wall_s)
    }

    /// Open a ledger file of `kind`. A new file records `kind`; an existing file of another kind
    /// is refused without a schema change.
    pub fn open_file_with_kind(
        path: impl AsRef<Path>,
        mode: OpenMode,
        kind: LedgerKind,
        now_wall_s: i64,
    ) -> Result<Self, StoreError> {
        ensure_safe_sqlite_version()?;
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        if mode == OpenMode::CreateOrOpen {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
        let conn = Connection::open_with_flags(path, flags)?;
        Self::configure_and_verify_pragmas(&conn, true)?;
        Self::migrate_and_wrap(conn, Some(path.to_path_buf()), kind, now_wall_s)
    }

    /// Open a new in-memory simulation ledger.
    pub fn open_in_memory(now_wall_s: i64) -> Result<Self, StoreError> {
        ensure_safe_sqlite_version()?;
        let conn = Connection::open_in_memory()?;
        Self::configure_and_verify_pragmas(&conn, false)?;
        Self::migrate_and_wrap(conn, None, LedgerKind::Simulation, now_wall_s)
    }

    fn migrate_and_wrap(
        mut conn: Connection,
        path: Option<PathBuf>,
        kind: LedgerKind,
        now_wall_s: i64,
    ) -> Result<Self, StoreError> {
        let schema_version = migrate(&mut conn, now_wall_s, Some(kind))?;
        // Read the stored kind again: the database, not the caller, is the authority.
        match stored_ledger_kind(&conn)? {
            Some(found) if found == kind => Ok(Self {
                conn,
                path,
                schema_version,
                ledger_kind: found,
            }),
            Some(found) => Err(StoreError::LedgerKindMismatch {
                found,
                requested: kind,
            }),
            None => Err(StoreError::Domain("ledger_state is not seeded".into())),
        }
    }

    pub fn ledger_kind(&self) -> LedgerKind {
        self.ledger_kind
    }

    fn configure_and_verify_pragmas(
        conn: &Connection,
        require_wal: bool,
    ) -> Result<(), StoreError> {
        conn.set_prepared_statement_cache_capacity(64);
        conn.busy_timeout(std::time::Duration::from_millis(250))?;
        if require_wal {
            let jm: String = conn
                .pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0))?;
            if !jm.eq_ignore_ascii_case("wal") {
                return Err(StoreError::PragmaVerificationFailed {
                    pragma: "journal_mode",
                    expected: "wal",
                    actual: jm,
                });
            }
            conn.pragma_update(None, "mmap_size", 67_108_864i64)?;
        }
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        conn.pragma_update(None, "cache_size", -16_000i64)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "recursive_triggers", "ON")?;
        conn.pragma_update(None, "trusted_schema", "OFF")?;

        // FULL (2) holds for every transaction of this connection. No writer lowers it.
        let sync: i64 = conn.pragma_query_value(None, "synchronous", |r| r.get(0))?;
        if sync != 2 {
            return Err(StoreError::PragmaVerificationFailed {
                pragma: "synchronous",
                expected: "2",
                actual: sync.to_string(),
            });
        }
        let fk: i64 = conn.pragma_query_value(None, "foreign_keys", |r| r.get(0))?;
        if fk != 1 {
            return Err(StoreError::PragmaVerificationFailed {
                pragma: "foreign_keys",
                expected: "1",
                actual: fk.to_string(),
            });
        }
        let rt: i64 = conn.pragma_query_value(None, "recursive_triggers", |r| r.get(0))?;
        if rt != 1 {
            return Err(StoreError::PragmaVerificationFailed {
                pragma: "recursive_triggers",
                expected: "1",
                actual: rt.to_string(),
            });
        }
        let ts: i64 = conn.pragma_query_value(None, "trusted_schema", |r| r.get(0))?;
        if ts != 0 {
            return Err(StoreError::PragmaVerificationFailed {
                pragma: "trusted_schema",
                expected: "0",
                actual: ts.to_string(),
            });
        }
        Ok(())
    }

    pub fn schema_version(&self) -> i64 {
        self.schema_version
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn sqlite_version(&self) -> Result<String, StoreError> {
        Ok(self
            .conn
            .query_row("SELECT sqlite_version()", [], |r| r.get(0))?)
    }

    /// Expose connection strictly for DDL/trigger verification harnesses.
    pub fn raw_connection(&self) -> &Connection {
        &self.conn
    }

    /// List all configured Google AI Ultra subscription profiles in display order.
    pub fn list_accounts(&self) -> Result<Vec<AccountProfileView>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT profile_id, alias, short_code, display_order, enabled, colab_auth,
                    keychain_service, keychain_account, gcp_project_id, bq_billing_table,
                    gcloud_config, adc_credentials_path, verified_subject_id
             FROM accounts
             ORDER BY display_order ASC, profile_id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(AccountProfileView {
                profile_id: r.get(0)?,
                alias: r.get(1)?,
                short_code: r.get(2)?,
                display_order: r.get::<_, i64>(3)? as u32,
                enabled: r.get::<_, i64>(4)? != 0,
                colab_auth: parse_auth_key(&r.get::<_, String>(5)?),
                keychain_service: r.get(6)?,
                keychain_account: r.get(7)?,
                gcp_project_id: r.get(8)?,
                bq_billing_table: r.get(9)?,
                gcloud_config: r.get(10)?,
                adc_credentials_path: r.get(11)?,
                verified_subject_id: r.get(12)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Create or update a subscription profile and ensure its isolated ledger state exists.
    pub fn upsert_account(
        &mut self,
        profile: &AccountProfileView,
        wall_s: i64,
    ) -> Result<AccountProfileView, StoreError> {
        let pid = profile.profile_id.trim().to_ascii_lowercase();
        let alias = profile.alias.trim();
        let short_code = profile.short_code.trim().to_ascii_uppercase();
        if pid.is_empty()
            || pid.len() > 32
            || !pid
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        {
            return Err(StoreError::Domain(
                "profile_id must be 1..32 lowercase alphanumeric, '-', or '_' characters".into(),
            ));
        }
        if alias.is_empty() || alias.len() > 32 {
            return Err(StoreError::Domain("alias must be 1..32 characters".into()));
        }
        if short_code.is_empty()
            || short_code.len() > 6
            || !short_code.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return Err(StoreError::Domain(
                "short_code must be 1..6 ASCII alphanumeric characters".into(),
            ));
        }
        if profile.keychain_service.trim().is_empty() || profile.keychain_account.trim().is_empty()
        {
            return Err(StoreError::Domain(
                "keychain_service and keychain_account must be non-empty".into(),
            ));
        }
        if profile.colab_auth == ultra_contract::ColabAuth::Invalid {
            return Err(StoreError::Domain("invalid colab_auth mode".into()));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing_order: Option<i64> = tx
            .query_row(
                "SELECT display_order FROM accounts WHERE profile_id = ?1",
                params![&pid],
                |r| r.get(0),
            )
            .optional()?;
        let order = match existing_order {
            Some(existing) => existing,
            None => {
                let next: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(display_order) + 1, 0) FROM accounts",
                    [],
                    |r| r.get(0),
                )?;
                next.max(i64::from(profile.display_order))
            }
        };
        tx.execute(
            "INSERT INTO accounts(
                profile_id, alias, short_code, display_order, enabled, colab_auth,
                keychain_service, keychain_account, gcp_project_id, bq_billing_table,
                gcloud_config, adc_credentials_path, created_wall_s
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(profile_id) DO UPDATE SET
                alias = excluded.alias,
                short_code = excluded.short_code,
                enabled = excluded.enabled,
                colab_auth = excluded.colab_auth,
                keychain_service = excluded.keychain_service,
                keychain_account = excluded.keychain_account,
                gcp_project_id = excluded.gcp_project_id,
                bq_billing_table = excluded.bq_billing_table,
                gcloud_config = excluded.gcloud_config,
                adc_credentials_path = excluded.adc_credentials_path",
            params![
                &pid,
                alias,
                &short_code,
                order,
                i64::from(profile.enabled),
                auth_key(profile.colab_auth),
                profile.keychain_service.trim(),
                profile.keychain_account.trim(),
                profile
                    .gcp_project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                profile
                    .bq_billing_table
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                profile
                    .gcloud_config
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                profile
                    .adc_credentials_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
                wall_s.max(0),
            ],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO account_ledger_state(profile_id, balance_observed_wall_s) VALUES (?1, ?2)",
            params![&pid, wall_s.max(0)],
        )?;
        append_audit_event(
            &tx,
            wall_s.max(0),
            "INFO",
            &format!("Account profile updated: {alias} ({short_code}, id={pid})"),
        )?;
        let saved = tx.query_row(
            "SELECT profile_id, alias, short_code, display_order, enabled, colab_auth,
                    keychain_service, keychain_account, gcp_project_id, bq_billing_table,
                    gcloud_config, adc_credentials_path, verified_subject_id
             FROM accounts WHERE profile_id = ?1",
            params![&pid],
            |r| {
                Ok(AccountProfileView {
                    profile_id: r.get(0)?,
                    alias: r.get(1)?,
                    short_code: r.get(2)?,
                    display_order: r.get::<_, i64>(3)? as u32,
                    enabled: r.get::<_, i64>(4)? != 0,
                    colab_auth: parse_auth_key(&r.get::<_, String>(5)?),
                    keychain_service: r.get(6)?,
                    keychain_account: r.get(7)?,
                    gcp_project_id: r.get(8)?,
                    bq_billing_table: r.get(9)?,
                    gcloud_config: r.get(10)?,
                    adc_credentials_path: r.get(11)?,
                    verified_subject_id: r.get(12)?,
                })
            },
        )?;
        tx.commit()?;
        Ok(saved)
    }

    /// Tag which account owns live `agy usage --json` readings while preserving inactive snapshots (Decision 3A).
    pub fn set_active_agy_account(
        &mut self,
        profile_id: &str,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM accounts WHERE profile_id = ?1)",
            params![profile_id],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(StoreError::Domain(format!(
                "Unknown account profile: {profile_id}"
            )));
        }
        tx.execute(
            "UPDATE account_agy_cache SET is_active_cli_account = 0 WHERE is_active_cli_account = 1",
            [],
        )?;
        tx.execute(
            "INSERT INTO account_agy_cache(profile_id, is_active_cli_account, observed_wall_s, ok, payload_json)
             VALUES (?1, 1, 0, 0, '')
             ON CONFLICT(profile_id) DO UPDATE SET is_active_cli_account = 1",
            params![profile_id],
        )?;
        append_audit_event(
            &tx,
            wall_s.max(0),
            "INFO",
            &format!("Active agy CLI account set to {profile_id} (inactive snapshot preserved)"),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Persist a verified lowercase SHA-256 email digest for an account profile and purge any
    /// contradictory `account_agy_cache` row belonging to a different email digest.
    pub fn update_account_email_hash(
        &mut self,
        profile_id: &str,
        email_hash: &str,
    ) -> Result<(), StoreError> {
        if email_hash.len() != 64
            || !email_hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(StoreError::Domain(
                "verified email hash must be 64 lowercase hex characters".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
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
        tx.commit()?;
        Ok(())
    }

    /// Verify that a requested `SetActiveAgyAccount` target matches the live signed-in `agy`
    /// CLI email digest (when account email digests are known). Returns `Ok(Err(reason))` on
    /// a confirmed mismatch so callers can refuse cross-account contamination cleanly.
    pub fn check_agy_account_match(
        &self,
        profile_id: &str,
        observed_email_hash: &str,
    ) -> Result<Result<(), String>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT profile_id, alias, short_code, enabled, verified_email_hash
             FROM accounts
             ORDER BY display_order ASC, profile_id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)? != 0,
                r.get::<_, Option<String>>(4)?,
            ))
        })?;
        let mut target: Option<(String, String, Option<String>)> = None;
        let mut actual_owner: Option<(String, String, String)> = None;
        for row in rows {
            let (pid, alias, short_code, enabled, email_hash) = row?;
            if pid == profile_id {
                target = Some((alias.clone(), short_code.clone(), email_hash.clone()));
            }
            if enabled && email_hash.as_deref() == Some(observed_email_hash) {
                actual_owner = Some((pid, alias, short_code));
            }
        }
        let Some((target_alias, _target_short, target_hash)) = target else {
            return Err(StoreError::Domain(format!(
                "Unknown account profile: {profile_id}"
            )));
        };
        if let Some((owner_pid, owner_alias, owner_short)) = actual_owner {
            if owner_pid != profile_id {
                return Ok(Err(format!(
                    "agy CLI is currently signed into {owner_alias} ({owner_short}), not {target_alias}. Sign into {target_alias} with `agy logout && agy login` first."
                )));
            }
            return Ok(Ok(()));
        }
        if let Some(expected) = target_hash
            && expected != observed_email_hash
        {
            return Ok(Err(format!(
                "agy CLI is signed into a different Google account than {target_alias}. Sign into {target_alias} with `agy logout && agy login` first."
            )));
        }
        Ok(Ok(()))
    }

    /// Attribute and store a live `agy usage --json` reading using the verified `agy login --status`
    /// email digest when available, preventing cross-account contamination while preserving authentic
    /// cached inactive snapshots (Decision 3A).
    pub fn upsert_agy_quota_with_identity(
        &mut self,
        observed_email_hash: Option<&str>,
        observed_wall_s: i64,
        ok: bool,
        payload_json: &str,
    ) -> Result<AgyAttributionOutcome, StoreError> {
        if let Some(hash) = observed_email_hash
            && (hash.len() != 64
                || !hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        {
            return Err(StoreError::Domain(
                "observed agy email hash must be 64 lowercase hex characters".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let enabled_accounts: Vec<(String, Option<String>)> = {
            let mut stmt = tx.prepare_cached(
                "SELECT profile_id, verified_email_hash
                 FROM accounts
                 WHERE enabled = 1
                 ORDER BY display_order ASC, profile_id ASC",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };
        let prev_active: Option<String> = tx
            .query_row(
                "SELECT profile_id FROM account_agy_cache WHERE is_active_cli_account = 1 LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;

        if let Some(hash) = observed_email_hash {
            if let Some((target_pid, _)) = enabled_accounts
                .iter()
                .find(|(_, email_h)| email_h.as_deref() == Some(hash))
            {
                let auto_switched = prev_active.as_deref() != Some(target_pid.as_str());
                tx.execute(
                    "UPDATE account_agy_cache
                     SET is_active_cli_account = 0
                     WHERE is_active_cli_account = 1 AND profile_id <> ?1",
                    params![target_pid],
                )?;
                // Clean out any contaminated/unverified row on other profiles that held this
                // email's quota or lacked an identity digest, while preserving authentic cached
                // snapshots belonging to each other account's own verified email digest.
                tx.execute(
                    "UPDATE account_agy_cache
                     SET observed_wall_s = 0,
                         ok = 0,
                         payload_json = '',
                         verified_email_hash = NULL
                     WHERE profile_id <> ?1
                       AND (verified_email_hash IS NULL OR verified_email_hash = ?2)",
                    params![target_pid, hash],
                )?;
                tx.execute(
                    "INSERT INTO account_agy_cache(
                        profile_id, is_active_cli_account, observed_wall_s, ok, payload_json, verified_email_hash
                     ) VALUES (?1, 1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(profile_id) DO UPDATE SET
                        is_active_cli_account = 1,
                        observed_wall_s = excluded.observed_wall_s,
                        ok = excluded.ok,
                        payload_json = excluded.payload_json,
                        verified_email_hash = excluded.verified_email_hash",
                    params![
                        target_pid,
                        observed_wall_s.max(0),
                        i64::from(ok),
                        payload_json,
                        hash
                    ],
                )?;
                if auto_switched {
                    append_audit_event(
                        &tx,
                        observed_wall_s.max(0),
                        "INFO",
                        &format!(
                            "Active agy CLI account auto-matched to {target_pid} via verified email digest"
                        ),
                    )?;
                }
                tx.commit()?;
                return Ok(AgyAttributionOutcome::Matched {
                    profile_id: target_pid.clone(),
                    auto_switched,
                });
            }

            // Fail closed: observed email does not match any currently verified account.
            // Never attribute this quota to another account.
            tx.execute(
                "UPDATE account_agy_cache SET is_active_cli_account = 0 WHERE is_active_cli_account = 1",
                [],
            )?;
            let awaiting = enabled_accounts
                .iter()
                .any(|(_, email_h)| email_h.is_none());
            tx.commit()?;
            return Ok(if awaiting {
                AgyAttributionOutcome::AwaitingAccountIdentity
            } else {
                AgyAttributionOutcome::UnmatchedAccount
            });
        }

        // No email digest available (e.g., offline tests, ADC, or agy without login status email).
        let target_pid = if let Some(active) = prev_active {
            active
        } else if enabled_accounts.len() <= 1 {
            enabled_accounts
                .first()
                .map(|(pid, _)| pid.clone())
                .unwrap_or_else(|| DEFAULT_PROFILE_ID.to_string())
        } else {
            tx.commit()?;
            return Ok(AgyAttributionOutcome::AwaitingAccountIdentity);
        };
        tx.execute(
            "UPDATE account_agy_cache
             SET is_active_cli_account = 0
             WHERE is_active_cli_account = 1 AND profile_id <> ?1",
            params![&target_pid],
        )?;
        tx.execute(
            "INSERT INTO account_agy_cache(profile_id, is_active_cli_account, observed_wall_s, ok, payload_json)
             VALUES (?1, 1, ?2, ?3, ?4)
             ON CONFLICT(profile_id) DO UPDATE SET
                 is_active_cli_account = 1,
                 observed_wall_s = excluded.observed_wall_s,
                 ok = excluded.ok,
                 payload_json = excluded.payload_json",
            params![&target_pid, observed_wall_s.max(0), i64::from(ok), payload_json],
        )?;
        tx.commit()?;
        Ok(AgyAttributionOutcome::Matched {
            profile_id: target_pid,
            auto_switched: false,
        })
    }

    /// Read the authoritative per-account `account_agy_cache` rows into memory.
    pub fn read_account_agy_cache(
        &self,
    ) -> Result<(Option<String>, HashMap<String, AccountAgyStatusView>), StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT profile_id, is_active_cli_account, observed_wall_s, payload_json
             FROM account_agy_cache",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)? != 0,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut active_pid: Option<String> = None;
        let mut map = HashMap::new();
        for row in rows {
            let (pid, active, obs, payload) = row?;
            if active {
                active_pid = Some(pid.clone());
            }
            let parsed = if payload.is_empty() {
                None
            } else {
                serde_json::from_str::<AgyQuotaView>(&payload).ok()
            };
            let effective_obs = parsed
                .as_ref()
                .and_then(|q| q.observed_wall_s)
                .or(if obs > 0 { Some(obs) } else { None });
            map.insert(
                pid,
                AccountAgyStatusView {
                    is_active_cli_account: active,
                    observed_wall_s: effective_obs,
                    quota: parsed,
                },
            );
        }
        Ok((active_pid, map))
    }

    /// Update the active `agy` account's live quota cache row, leaving inactive cached snapshots untouched.
    pub fn upsert_active_agy_quota(
        &mut self,
        observed_wall_s: i64,
        ok: bool,
        payload_json: &str,
    ) -> Result<String, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active_id: String = tx
            .query_row(
                "SELECT profile_id FROM account_agy_cache WHERE is_active_cli_account = 1 LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_else(|| DEFAULT_PROFILE_ID.to_string());
        tx.execute(
            "UPDATE account_agy_cache
             SET is_active_cli_account = 0
             WHERE is_active_cli_account = 1 AND profile_id <> ?1",
            params![&active_id],
        )?;
        tx.execute(
            "INSERT INTO account_agy_cache(profile_id, is_active_cli_account, observed_wall_s, ok, payload_json)
             VALUES (?1, 1, ?2, ?3, ?4)
             ON CONFLICT(profile_id) DO UPDATE SET
                 is_active_cli_account = 1,
                 observed_wall_s = excluded.observed_wall_s,
                 ok = excluded.ok,
                 payload_json = excluded.payload_json",
            params![&active_id, observed_wall_s.max(0), i64::from(ok), payload_json],
        )?;
        tx.commit()?;
        Ok(active_id)
    }

    /// Store per-account GCP billing or Colab API service status cache row.
    pub fn upsert_account_telemetry(
        &mut self,
        profile_id: &str,
        source_key: &str,
        observed_wall_s: i64,
        ok: bool,
        payload_json: &str,
        audit_note: Option<&str>,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO account_telemetry_cache(profile_id, source_key, observed_wall_s, ok, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(profile_id, source_key) DO UPDATE SET
                 observed_wall_s = excluded.observed_wall_s,
                 ok = excluded.ok,
                 payload_json = excluded.payload_json",
            params![
                profile_id,
                source_key,
                observed_wall_s.max(0),
                i64::from(ok),
                payload_json
            ],
        )?;
        if profile_id == DEFAULT_PROFILE_ID {
            tx.execute(
                "INSERT INTO live_telemetry_cache(source_key, observed_wall_s, ok, payload_json)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(source_key) DO UPDATE SET
                     observed_wall_s = excluded.observed_wall_s,
                     ok = excluded.ok,
                     payload_json = excluded.payload_json",
                params![source_key, observed_wall_s.max(0), i64::from(ok), payload_json],
            )?;
        }
        if let Some(note) = audit_note {
            append_audit_event(&tx, observed_wall_s.max(0), if ok { "INFO" } else { "WARN" }, note)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Record a per-account verification gate (e.g. G1 teardown or G11 burn calibration).
    #[allow(clippy::too_many_arguments)]
    pub fn record_account_gate(
        &mut self,
        profile_id: &str,
        gate_id: &str,
        status: GateStatus,
        tail_s_unlocked: Option<u64>,
        evidence_summary: &str,
        detail: &str,
        verified_wall_s: i64,
    ) -> Result<i64, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO account_gate_audit_seq(
                profile_id, gate_id, status, tail_s_unlocked, evidence_summary, detail, verified_wall_s
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                profile_id,
                gate_id,
                status.as_str(),
                tail_s_unlocked.map(|v| v as i64),
                evidence_summary,
                detail,
                verified_wall_s,
            ],
        )?;
        let seq = tx.last_insert_rowid();
        append_audit_event(
            &tx,
            verified_wall_s,
            if status == GateStatus::Fail {
                "CRITICAL"
            } else {
                "INFO"
            },
            &format!(
                "Account {profile_id} gate {gate_id} -> {} (#seq {seq}): {evidence_summary}",
                status.as_str()
            ),
        )?;
        tx.commit()?;
        Ok(seq)
    }

    /// Atomic `BEGIN IMMEDIATE` Colab admission evaluation + lease + `effect_outbox` commit (default profile).
    #[allow(clippy::too_many_arguments)]
    pub fn admit_lease(
        &mut self,
        policy: &AdmissionPolicy,
        idempotency_key: &str,
        lease_id: &str,
        owner_id: &str,
        accelerator: Accelerator,
        ttl_s: Seconds,
        requested_tail_s: Option<Seconds>,
        job_label: &str,
        replacing_lease_id: Option<&str>,
        now_wall_s: i64,
    ) -> Result<(Option<String>, ultra_domain::AdmissionDecision), StoreError> {
        self.admit_lease_for_account(
            policy,
            DEFAULT_PROFILE_ID,
            idempotency_key,
            lease_id,
            owner_id,
            accelerator,
            ttl_s,
            requested_tail_s,
            job_label,
            replacing_lease_id,
            now_wall_s,
        )
    }

    /// Atomic `BEGIN IMMEDIATE` Colab admission scoped to `profile_id` while pooling `owner_budgets` across accounts (Decision 2A).
    #[allow(clippy::too_many_arguments)]
    pub fn admit_lease_for_account(
        &mut self,
        policy: &AdmissionPolicy,
        profile_id: &str,
        idempotency_key: &str,
        lease_id: &str,
        owner_id: &str,
        accelerator: Accelerator,
        ttl_s: Seconds,
        requested_tail_s: Option<Seconds>,
        job_label: &str,
        replacing_lease_id: Option<&str>,
        now_wall_s: i64,
    ) -> Result<(Option<String>, ultra_domain::AdmissionDecision), StoreError> {
        if self.ledger_kind == LedgerKind::Production {
            return Err(StoreError::Domain(
                "Runtime control requires verified lease evidence. Simulation only.".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Idempotent replay: if this idempotency_key already created a lease, return it cleanly.
        if let Ok(existing_lease_id) = tx.query_row(
            "SELECT lease_id FROM leases WHERE idempotency_key = ?1",
            params![idempotency_key],
            |r| r.get::<_, String>(0),
        ) {
            let rate: i64 = tx.query_row(
                "SELECT rate_max_mcu_h FROM leases WHERE lease_id = ?1",
                params![existing_lease_id],
                |r| r.get(0),
            )?;
            let reserved: i64 = tx.query_row(
                "SELECT reserved_mcu FROM leases WHERE lease_id = ?1",
                params![existing_lease_id],
                |r| r.get(0),
            )?;
            let tail: i64 = tx.query_row(
                "SELECT tail_s FROM leases WHERE lease_id = ?1",
                params![existing_lease_id],
                |r| r.get(0),
            )?;
            tx.commit()?;
            return Ok((
                Some(existing_lease_id),
                ultra_domain::AdmissionDecision {
                    allowed: true,
                    effective_tail_s: Seconds(tail as u64),
                    proposed_reserved_mcu: MilliCu(reserved),
                    combined_rate_mcu_h: MilliCu(rate),
                    overrun_exposure_mcu: MilliCu::ZERO,
                    required_floor_mcu: policy.hard_cliff_mcu,
                    projected_post_admission_mcu: policy.hard_cliff_mcu,
                    projected_worst_case_after_overrun_mcu: policy.hard_cliff_mcu,
                    reasons: vec![],
                },
            ));
        }

        let (
            observed_balance_mcu,
            balance_observed_wall_s,
            expiring_tranche_mcu,
            oldest_tranche_age_days,
            unsettled_delayed_charges_mcu,
            reconciliation_pending,
            last_release_confirmed_wall_s,
        ): (i64, i64, i64, i64, i64, i64, Option<i64>) = tx
            .query_row(
                "SELECT observed_balance_mcu, balance_observed_wall_s, expiring_tranche_mcu,
                        oldest_tranche_age_days, unsettled_delayed_charges_mcu, reconciliation_pending,
                        last_release_confirmed_wall_s
                 FROM account_ledger_state WHERE profile_id = ?1",
                params![profile_id],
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
            .map_err(|_| StoreError::Domain(format!("Unknown account profile: {profile_id}")))?;

        let (owner_limit, owner_used): (i64, i64) = tx
            .query_row(
                "SELECT colab_limit_mcu, colab_used_mcu FROM owner_budgets WHERE owner_id = ?1",
                params![owner_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| StoreError::OwnerNotFound(owner_id.to_string()))?;

        // Owner budget is pooled across accounts (Decision 2A).
        let reserved_by_owner: i64 = tx.query_row(
            "SELECT COALESCE(SUM(reserved_mcu), 0) FROM leases
             WHERE owner_id = ?1 AND state NOT IN ('RELEASED','VOIDED')",
            [owner_id],
            |row| row.get(0),
        )?;
        // A simulation account has no verified Google subject until a check records one.
        let subject: String = tx
            .query_row(
                "SELECT verified_subject_id FROM accounts WHERE profile_id = ?1",
                params![profile_id],
                |r| r.get::<_, Option<String>>(0),
            )?
            .unwrap_or_else(|| simulation_subject_id(profile_id));

        // Lane occupancy and the 18,000 mCU/h cap cover all accounts (Decision D6, Option 6A).
        // The reservation and release cooldown stay with the balance that they draw on. A lease
        // without a subject counts against every balance.
        let mut active_leases = Vec::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT lease_id, lane, accelerator, state, rate_max_mcu_h, reserved_mcu,
                        release_confirmed_wall_s,
                        (profile_id = ?1 OR verified_subject_id IS NULL OR verified_subject_id = ?2)
                 FROM leases WHERE state NOT IN ('RELEASED','VOIDED')",
            )?;
            let rows = stmt.query_map(params![profile_id, &subject], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                    r.get::<_, bool>(7)?,
                ))
            })?;
            for row in rows {
                let (id, lane_s, acc_s, st_s, rate, res, rel, shares_balance) = row?;
                let lane = ultra_domain::LaneKind::parse(&lane_s)
                    .ok_or_else(|| StoreError::Domain(format!("invalid lane in db: {lane_s}")))?;
                let acc = Accelerator::parse(&acc_s)
                    .ok_or_else(|| StoreError::Domain(format!("invalid acc in db: {acc_s}")))?;
                let st = LeaseState::parse(&st_s)
                    .ok_or_else(|| StoreError::Domain(format!("invalid state in db: {st_s}")))?;
                active_leases.push(ActiveLeaseSummary {
                    lease_id: id,
                    lane,
                    accelerator: acc,
                    state: st,
                    rate_max_mcu_h: MilliCu(rate),
                    reserved_mcu: MilliCu(if shares_balance { res } else { 0 }),
                    release_confirmed_wall_s: rel.filter(|_| shares_balance),
                });
            }
        }

        // Check live gate status (latest record per gate G1..G12)
        let (gates_g1_g3_passed, all_12_gates_current) = Self::read_gate_readiness(&tx)?;

        let input = AdmissionInput {
            now_wall_s,
            observed_balance_mcu: MilliCu(observed_balance_mcu),
            balance_observed_wall_s,
            expiring_tranche_mcu: MilliCu(expiring_tranche_mcu),
            oldest_fifo_tranche_age_days: oldest_tranche_age_days as u16,
            unsettled_delayed_charges_mcu: MilliCu(unsettled_delayed_charges_mcu),
            active_leases,
            last_release_confirmed_wall_s,
            reconciliation_pending: reconciliation_pending != 0,
            gates_g1_g3_passed,
            all_12_gates_current,
            proposed_accelerator: accelerator,
            proposed_ttl_s: ttl_s,
            requested_tail_s,
            owner_remaining_mcu: MilliCu(
                owner_limit
                    .saturating_sub(owner_used)
                    .saturating_sub(reserved_by_owner)
                    .max(0),
            ),
            replacing_lease_id: replacing_lease_id.map(str::to_string),
        };

        let decision = evaluate_admission(policy, &input);
        if !decision.allowed {
            append_audit_event(
                &tx,
                now_wall_s,
                "WARN",
                &format!(
                    "Admission REJECTED for {} on {} ({}): {:?}",
                    owner_id,
                    profile_id,
                    accelerator.short_name(),
                    decision.reasons
                ),
            )?;
            tx.commit()?;
            return Ok((None, decision));
        }

        tx.execute(
            "INSERT INTO leases(
                lease_id, idempotency_key, owner_id, lane, accelerator, state,
                rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label, profile_id,
                verified_subject_id, hardware_key
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'RESERVED', ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                lease_id,
                idempotency_key,
                owner_id,
                accelerator.lane().as_str(),
                accelerator.short_name(),
                accelerator.surged_rate_mcu_h().0,
                ttl_s.0 as i64,
                decision.effective_tail_s.0 as i64,
                decision.proposed_reserved_mcu.0,
                now_wall_s,
                job_label,
                profile_id,
                &subject,
                HardwareSpecKey::from_accelerator(accelerator).canonical_key(),
            ],
        )?;

        enqueue_effect(
            &tx,
            NewOutboxEffect {
                idempotency_key: &format!("start:{idempotency_key}"),
                lease_id,
                effect_kind: "START_RUNTIME",
                payload_json: &serde_json::json!({
                    "lease_id": lease_id,
                    "account_id": profile_id,
                    "accelerator": accelerator.short_name(),
                    "ttl_s": ttl_s.0,
                    "tail_s": decision.effective_tail_s.0,
                })
                .to_string(),
                wall_s: now_wall_s,
            },
        )?;

        append_audit_event(
            &tx,
            now_wall_s,
            "INFO",
            &format!(
                "Lease {} RESERVED on {} ({} {} mCU held, tail {}s)",
                lease_id,
                profile_id,
                accelerator.short_name(),
                decision.proposed_reserved_mcu.0,
                decision.effective_tail_s.0
            ),
        )?;

        tx.commit()?;
        Ok((Some(lease_id.to_string()), decision))
    }

    /// Transition a lease state with strict FSM validation.
    pub fn transition_lease(
        &mut self,
        lease_id: &str,
        next: LeaseState,
        wall_s: i64,
        note: &str,
    ) -> Result<(), StoreError> {
        if self.ledger_kind == LedgerKind::Production {
            return Err(StoreError::Domain(
                "Runtime control requires verified lease evidence. Simulation only.".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (current_s, lease_profile_id, stop_requested_wall_s, quarantined): (
            String,
            String,
            Option<i64>,
            bool,
        ) = tx
            .query_row(
                "SELECT state, profile_id, stop_requested_wall_s, quarantined
                 FROM leases WHERE lease_id = ?1",
                params![lease_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .map_err(|_| StoreError::LeaseNotFound(lease_id.to_string()))?;
        let current = LeaseState::parse(&current_s)
            .ok_or_else(|| StoreError::Domain(format!("unknown state {current_s}")))?;
        let (create_sent, create_refused) = crate::runtime_control::create_evidence(&tx, lease_id)?;
        let latched = stop_requested_wall_s.is_some();
        let allowed = if current == next {
            !(latched && matches!(next, LeaseState::Starting | LeaseState::Active))
        } else if next == LeaseState::Voided {
            // The same predicate as the `cs_monotone` trigger.
            !quarantined && can_transition_to_voided(current, create_sent, create_refused)
        } else {
            can_transition_with_latch(current, next, stop_requested_wall_s, create_sent)
        };
        if !allowed {
            return Err(StoreError::Domain(format!(
                "illegal lease transition {} -> {}{}",
                current.as_str(),
                next.as_str(),
                if latched { " (stop latched)" } else { "" }
            )));
        }

        match next {
            LeaseState::ReleaseConfirmed => {
                tx.execute(
                    // A repeat keeps the first confirmation time: the ledger never moves it.
                    "UPDATE leases SET state = 'RELEASE_CONFIRMED',
                            release_confirmed_wall_s = COALESCE(release_confirmed_wall_s, ?1)
                     WHERE lease_id = ?2",
                    params![wall_s, lease_id],
                )?;
                tx.execute(
                    "UPDATE account_ledger_state SET last_release_confirmed_wall_s = MAX(COALESCE(last_release_confirmed_wall_s, 0), ?1) WHERE profile_id = ?2",
                    params![wall_s, &lease_profile_id],
                )?;
                if lease_profile_id == DEFAULT_PROFILE_ID {
                    tx.execute(
                        "UPDATE ledger_state SET last_release_confirmed_wall_s = MAX(COALESCE(last_release_confirmed_wall_s, 0), ?1) WHERE id = 1",
                        params![wall_s],
                    )?;
                }
            }
            LeaseState::Settling => {
                tx.execute(
                    "UPDATE leases SET state = 'SETTLING' WHERE lease_id = ?1",
                    params![lease_id],
                )?;
            }
            LeaseState::Released => {
                // Verify fresh balance observation >= release_confirmed_wall_s + 1200 for THIS account before releasing.
                let rel_wall: Option<i64> = tx.query_row(
                    "SELECT release_confirmed_wall_s FROM leases WHERE lease_id = ?1",
                    params![lease_id],
                    |r| r.get(0),
                )?;
                let rel_wall = rel_wall.ok_or_else(|| {
                    StoreError::Domain(
                        "cannot release lease without release_confirmed_wall_s".into(),
                    )
                })?;
                let bal_wall: i64 = tx.query_row(
                    "SELECT balance_observed_wall_s FROM account_ledger_state WHERE profile_id = ?1",
                    params![&lease_profile_id],
                    |r| r.get(0),
                )?;
                if bal_wall < rel_wall + 1_200 {
                    return Err(StoreError::Domain(format!(
                        "settlement requires refreshed balance at or after {} (last observed {})",
                        rel_wall + 1_200,
                        bal_wall
                    )));
                }
                tx.execute(
                    "UPDATE leases SET state = 'RELEASED', settled_wall_s = ?1 WHERE lease_id = ?2",
                    params![wall_s, lease_id],
                )?;
                // Releasing a hold does not prove the amount consumed.
            }
            LeaseState::StopRequested => {
                tx.execute(
                    "UPDATE leases SET state = 'STOP_REQUESTED',
                            stop_requested_wall_s = COALESCE(stop_requested_wall_s, ?1)
                     WHERE lease_id = ?2",
                    params![wall_s, lease_id],
                )?;
            }
            LeaseState::Voided => {
                tx.execute(
                    "UPDATE leases SET state = 'VOIDED' WHERE lease_id = ?1",
                    params![lease_id],
                )?;
                crate::runtime_control::close_unsent_start(&tx, lease_id, wall_s)?;
            }
            _ => {
                tx.execute(
                    "UPDATE leases SET state = ?1 WHERE lease_id = ?2",
                    params![next.as_str(), lease_id],
                )?;
            }
        }

        append_audit_event(
            &tx,
            wall_s,
            if matches!(next, LeaseState::Unknown | LeaseState::StopRequested) {
                "WARN"
            } else {
                "INFO"
            },
            &format!("Lease {lease_id} -> {}: {note}", next.as_str()),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Durable stop / emergency kill request: moves targeted active leases to `STOP_REQUESTED`
    /// and writes durable `effect_outbox` entries in one `BEGIN IMMEDIATE` transaction.
    /// Does NOT start the 1,200 s settlement cooldown until provider release is confirmed!
    pub fn request_stop(
        &mut self,
        idempotency_key: &str,
        target_lease_id: Option<&str>,
        reason: &str,
        wall_s: i64,
    ) -> Result<(KillOutcome, Vec<String>, Vec<i64>), StoreError> {
        self.stop_transaction(idempotency_key, target_lease_id, None, reason, wall_s)
    }

    /// Compare the displayed set and enqueue effects under the same SQLite write lock.
    pub fn stop_targets(
        &mut self,
        key: &str,
        expected: &[String],
        reason: &str,
        wall_s: i64,
    ) -> Result<(KillOutcome, Vec<String>, Vec<i64>), StoreError> {
        self.stop_transaction(key, None, Some(expected), reason, wall_s)
    }

    fn stop_transaction(
        &mut self,
        idempotency_key: &str,
        target_lease_id: Option<&str>,
        expected: Option<&[String]>,
        reason: &str,
        wall_s: i64,
    ) -> Result<(KillOutcome, Vec<String>, Vec<i64>), StoreError> {
        if self.ledger_kind == LedgerKind::Production {
            return Err(StoreError::Domain("Runtime control is disabled".into()));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let lease_ids: Vec<String> = {
            let mut stmt = tx.prepare_cached(
                "SELECT lease_id FROM leases
                 WHERE state IN ('RESERVED','STARTING','ACTIVE','UNKNOWN','STOP_REQUESTED')
                   AND (?1 IS NULL OR lease_id = ?1) ORDER BY lease_id",
            )?;
            stmt.query_map(params![target_lease_id], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        if let Some(ids) = expected {
            let mut frozen = ids.to_vec();
            frozen.sort_unstable();
            if frozen.is_empty() || frozen != lease_ids {
                return Err(StoreError::Domain(
                    "Stop targets changed. Review the leases again.".into(),
                ));
            }
        }

        if lease_ids.is_empty() {
            append_audit_event(
                &tx,
                wall_s,
                "INFO",
                &format!("Stop requested ({reason}): no active leases to stop"),
            )?;
            tx.commit()?;
            return Ok((KillOutcome::Settled, vec![], vec![]));
        }

        let mut outbox_ids = Vec::new();
        for lid in &lease_ids {
            tx.execute(
                "UPDATE leases SET state = 'STOP_REQUESTED',
                        stop_requested_wall_s = COALESCE(stop_requested_wall_s, ?2)
                 WHERE lease_id = ?1",
                params![lid, wall_s],
            )?;
            let oid = enqueue_effect(
                &tx,
                NewOutboxEffect {
                    idempotency_key: &format!("stop:{idempotency_key}:{lid}"),
                    lease_id: lid,
                    effect_kind: if target_lease_id.is_none()
                        && !(expected.is_some() && lease_ids.len() == 1)
                    {
                        "EMERGENCY_KILL"
                    } else {
                        "UNASSIGN_RUNTIME"
                    },
                    payload_json: &serde_json::json!({
                        "lease_id": lid,
                        "reason": reason,
                    })
                    .to_string(),
                    wall_s,
                },
            )?;
            outbox_ids.push(oid);
        }

        append_audit_event(
            &tx,
            wall_s,
            "CRITICAL",
            &format!(
                "STOP_REQUESTED recorded for {} lease(s) ({reason}); awaiting provider release confirmation",
                lease_ids.len()
            ),
        )?;
        tx.commit()?;
        Ok((KillOutcome::StopRequested, lease_ids, outbox_ids))
    }

    /// Mark an outbox item status after external dispatch/ack.
    pub fn set_outbox_status(
        &mut self,
        outbox_id: i64,
        status: OutboxStatus,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        mark_effect_status(&tx, outbox_id, status, wall_s)?;
        tx.commit()?;
        Ok(())
    }

    /// Record a sleep gap or reboot event: sets `reconciliation_pending = 1`, moves any
    /// `STARTING`/`ACTIVE` leases to `UNKNOWN`, and enqueues durable `RECONCILE_RUNTIME` effects.
    pub fn record_sleep_or_reboot_interruption(
        &mut self,
        boot_uuid: &str,
        uptime_ns: u64,
        monotonic_ns: u64,
        wall_s: i64,
        sleep_gap_s: u64,
        rebooted: bool,
    ) -> Result<Vec<String>, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE ledger_state SET reconciliation_pending = CASE
                WHEN EXISTS (SELECT 1 FROM leases WHERE state NOT IN ('RELEASED','VOIDED')) THEN 1
                ELSE reconciliation_pending END, boot_uuid = ?1, last_uptime_ns = ?2, last_monotonic_ns = ?3, last_wall_s = ?4 WHERE id = 1",
            params![boot_uuid, uptime_ns as i64, monotonic_ns as i64, wall_s],
        )?;
        tx.execute(
            "UPDATE account_ledger_state
             SET reconciliation_pending = 1
             WHERE EXISTS (
                 SELECT 1 FROM leases
                 WHERE leases.profile_id = account_ledger_state.profile_id
                   AND leases.state NOT IN ('RELEASED','VOIDED')
             )",
            [],
        )?;

        let mut affected = Vec::new();
        let mut previous = Vec::new();
        let mut rate = 0i64;
        {
            let mut stmt = tx.prepare_cached(
                "SELECT lease_id, lane, state, rate_max_mcu_h,
                        image_changed_wall_s IS NOT NULL AND sleep_reconcile_wall_s IS NULL
                 FROM leases
                 WHERE state IN ('RESERVED','STARTING','ACTIVE','STOP_REQUESTED','UNKNOWN') ORDER BY lane",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let lane: String = row.get(1)?;
                let state: String = row.get(2)?;
                rate += row.get::<_, i64>(3)?;
                previous.push(format!("{lane} {state}"));
                // A lease that waits for a new G4 is `UNKNOWN`, but its runtime ran up to now.
                if matches!(state.as_str(), "STARTING" | "ACTIVE" | "STOP_REQUESTED")
                    || row.get::<_, bool>(4)?
                {
                    affected.push(row.get::<_, String>(0)?);
                }
            }
        }
        let before = if previous.is_empty() {
            "Idle".into()
        } else {
            previous.join(", ")
        };
        append_audit_event(
            &tx,
            wall_s,
            "INFO",
            &format!("Before interruption: {before} | {rate} mCU/h"),
        )?;

        for lid in &affected {
            // `image_changed_wall_s` stays: only a new G4 pass answers an image change.
            tx.execute(
                "UPDATE leases SET state = 'UNKNOWN', sleep_reconcile_wall_s = ?2
                 WHERE lease_id = ?1",
                params![lid, wall_s],
            )?;
            enqueue_effect(
                &tx,
                NewOutboxEffect {
                    idempotency_key: &format!("reconcile:{wall_s}:{lid}"),
                    lease_id: lid,
                    effect_kind: "RECONCILE_RUNTIME",
                    payload_json: &serde_json::json!({
                        "lease_id": lid,
                        "sleep_gap_s": sleep_gap_s,
                        "rebooted": rebooted,
                    })
                    .to_string(),
                    wall_s,
                },
            )?;
        }

        let kind = if rebooted {
            "reboot"
        } else {
            "macOS sleep gap"
        };
        append_audit_event(
            &tx,
            wall_s,
            "WARN",
            &format!(
                "Detected {kind} ({sleep_gap_s}s): admission held; {} lease(s) marked UNKNOWN for reconciliation",
                affected.len()
            ),
        )?;
        tx.commit()?;
        Ok(affected)
    }

    pub fn update_clock_sample(
        &mut self,
        boot_uuid: &str,
        uptime_ns: u64,
        monotonic_ns: u64,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE ledger_state SET boot_uuid = ?1, last_uptime_ns = ?2, last_monotonic_ns = ?3, last_wall_s = ?4 WHERE id = 1",
            params![boot_uuid, uptime_ns as i64, monotonic_ns as i64, wall_s],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Return `(lease_id, release_confirmed_wall_s)` for all leases currently in `SETTLING`.
    pub fn settling_leases(&self) -> Result<Vec<(String, i64)>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT lease_id, release_confirmed_wall_s
             FROM leases
             WHERE state = 'SETTLING' AND release_confirmed_wall_s IS NOT NULL
             ORDER BY release_confirmed_wall_s ASC",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Finalize every `SETTLING` lease whose `release_confirmed_wall_s + cooldown_s` has elapsed
    /// AND whose `balance_observed_wall_s >= release_confirmed_wall_s + cooldown_s`.
    pub fn auto_finalize_settled_leases(
        &mut self,
        now_wall_s: i64,
        cooldown_s: u64,
    ) -> Result<Vec<String>, StoreError> {
        if self.ledger_kind == LedgerKind::Production {
            return Err(StoreError::Domain(
                "Runtime control requires verified lease evidence. Simulation only.".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let cooldown = cooldown_s as i64;
        let ready: Vec<String> = {
            let mut stmt = tx.prepare_cached(
                "SELECT l.lease_id, l.release_confirmed_wall_s, s.balance_observed_wall_s
                 FROM leases l
                 JOIN account_ledger_state s ON s.profile_id = l.profile_id
                 WHERE l.state = 'SETTLING' AND l.release_confirmed_wall_s IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (lid, rel_wall, bal_wall) = row?;
                let ready_at = rel_wall.saturating_add(cooldown);
                if now_wall_s >= ready_at && bal_wall >= ready_at {
                    out.push(lid);
                }
            }
            out
        };
        if ready.is_empty() {
            tx.commit()?;
            return Ok(Vec::new());
        }
        let mut finalized = Vec::with_capacity(ready.len());
        for lid in ready {
            tx.execute(
                "UPDATE leases SET state = 'RELEASED', settled_wall_s = ?1 WHERE lease_id = ?2",
                params![now_wall_s, lid],
            )?;
            append_audit_event(
                &tx,
                now_wall_s,
                "INFO",
                &format!("Lease {lid} -> RELEASED: Cooldown elapsed and post-release balance verified"),
            )?;
            finalized.push(lid);
        }
        tx.commit()?;
        Ok(finalized)
    }

    pub fn clear_reconciliation_flag(&mut self, wall_s: i64, note: &str) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let unresolved: i64 = tx.query_row(
            "SELECT
                (SELECT COUNT(*) FROM leases
                  WHERE state IN ('UNKNOWN','STOP_REQUESTED')
                     OR (quarantined = 1 AND state NOT IN ('RELEASED','VOIDED')))
              + (SELECT COUNT(*) FROM gce_leases
                  WHERE state IN ('UNKNOWN','STOP_REQUESTED'))
              + (SELECT COUNT(*) FROM gce_reconciliation_holds h
                   JOIN gce_leases l ON l.lease_id = h.lease_id
                  WHERE h.cleared_wall_s IS NULL
                    AND l.state NOT IN ('SETTLED','VOIDED'))",
            [],
            |r| r.get(0),
        )?;
        if unresolved > 0 {
            return Err(StoreError::Domain(format!(
                "cannot clear reconciliation while {unresolved} lease(s) remain UNKNOWN, STOP_REQUESTED or quarantined"
            )));
        }
        tx.execute(
            "UPDATE gce_reconciliation_holds
                SET cleared_wall_s = ?1, cleared_note = ?2
              WHERE cleared_wall_s IS NULL",
            params![wall_s, note],
        )?;
        tx.execute(
            "UPDATE ledger_state SET reconciliation_pending = 0 WHERE id = 1",
            [],
        )?;
        tx.execute(
            "UPDATE account_ledger_state SET reconciliation_pending = 0",
            [],
        )?;
        append_audit_event(
            &tx,
            wall_s,
            "INFO",
            &format!("Reconciliation complete: {note}"),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_balance_refresh(
        &mut self,
        balance_mcu: MilliCu,
        observed_wall_s: i64,
        oldest_tranche_age_days: u16,
    ) -> Result<(), StoreError> {
        self.record_balance_refresh_for_account(
            DEFAULT_PROFILE_ID,
            balance_mcu,
            observed_wall_s,
            oldest_tranche_age_days,
        )
    }

    pub fn record_balance_refresh_for_account(
        &mut self,
        profile_id: &str,
        balance_mcu: MilliCu,
        observed_wall_s: i64,
        oldest_tranche_age_days: u16,
    ) -> Result<(), StoreError> {
        if self.ledger_kind == LedgerKind::Production {
            return Err(StoreError::Domain(
                "Runtime control requires verified lease evidence. Simulation only.".into(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE account_ledger_state
             SET observed_balance_mcu = ?1, balance_observed_wall_s = ?2,
                 oldest_tranche_age_days = ?3, colab_balance_recorded = 1
             WHERE profile_id = ?4",
            params![
                balance_mcu.0,
                observed_wall_s,
                i64::from(oldest_tranche_age_days),
                profile_id,
            ],
        )?;
        if updated == 0 {
            return Err(StoreError::Domain(format!(
                "Unknown account profile: {profile_id}"
            )));
        }
        if profile_id == DEFAULT_PROFILE_ID {
            tx.execute(
                "UPDATE ledger_state SET observed_balance_mcu = ?1, balance_observed_wall_s = ?2, oldest_tranche_age_days = ?3, colab_balance_recorded = 1 WHERE id = 1",
                params![balance_mcu.0, observed_wall_s, i64::from(oldest_tranche_age_days)],
            )?;
        }
        append_audit_event(
            &tx,
            observed_wall_s,
            "INFO",
            &format!(
                "Colab balance refreshed ({profile_id}): {} CU (oldest tranche {}d)",
                balance_mcu.format_cu(),
                oldest_tranche_age_days
            ),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_gate(
        &mut self,
        gate_id: &str,
        status: GateStatus,
        tail_s_unlocked: Option<u64>,
        evidence_summary: &str,
        detail: &str,
        verified_wall_s: i64,
    ) -> Result<i64, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO gate_audit_seq(gate_id, status, tail_s_unlocked, evidence_summary, detail, verified_wall_s) 
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                gate_id,
                status.as_str(),
                tail_s_unlocked.map(|v| v as i64),
                evidence_summary,
                detail,
                verified_wall_s,
            ],
        )?;
        let seq = tx.last_insert_rowid();
        if gate_id == "G4" {
            let sock = match status {
                GateStatus::Pass => "PASS",
                GateStatus::Fail => "VIOLATION",
                GateStatus::Stale => "STALE",
                GateStatus::Pending => "UNKNOWN",
            };
            tx.execute(
                "UPDATE ledger_state SET colab_socket_state = ?1, colab_socket_detail = ?2 WHERE id = 1",
                params![sock, evidence_summary],
            )?;
        }
        append_audit_event(
            &tx,
            verified_wall_s,
            if status == GateStatus::Fail {
                "CRITICAL"
            } else {
                "INFO"
            },
            &format!(
                "Gate {gate_id} -> {} (#seq {seq}): {evidence_summary}",
                status.as_str()
            ),
        )?;
        tx.commit()?;
        Ok(seq)
    }

    pub fn record_bench_receipt(
        &mut self,
        receipt: &BenchReceipt,
        wall_s: i64,
    ) -> Result<String, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO bench_receipts( 
                receipt_id, model_rev, experiment, kl_divergence, ppl_delta_pct, 
                delta_nll, tier4_passed, tier4_total, created_wall_s 
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                receipt.receipt_id,
                receipt.model_rev,
                receipt.experiment,
                receipt.kl_divergence,
                receipt.ppl_delta_pct,
                receipt.delta_nll,
                i64::from(receipt.tier4_passed),
                i64::from(receipt.tier4_total),
                wall_s,
            ],
        )?;
        let verdict: String = tx.query_row(
            "SELECT verdict FROM bench_receipts WHERE receipt_id = ?1",
            params![receipt.receipt_id],
            |r| r.get(0),
        )?;
        append_audit_event(
            &tx,
            wall_s,
            if verdict == "PASS" { "INFO" } else { "WARN" },
            &format!(
                "Bench receipt {} ({}) -> {}",
                receipt.receipt_id, receipt.experiment, verdict
            ),
        )?;
        tx.commit()?;
        Ok(verdict)
    }

    pub fn reserve_gcp_spend(
        &mut self,
        idempotency_key: &str,
        owner_id: &str,
        project_id: &str,
        route: &str,
        max_cost_uusd: MicroUsd,
        wall_s: i64,
    ) -> Result<i64, StoreError> {
        self.reserve_gcp_spend_for_account(
            DEFAULT_PROFILE_ID,
            idempotency_key,
            owner_id,
            project_id,
            route,
            max_cost_uusd,
            wall_s,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn reserve_gcp_spend_for_account(
        &mut self,
        profile_id: &str,
        idempotency_key: &str,
        owner_id: &str,
        project_id: &str,
        route: &str,
        max_cost_uusd: MicroUsd,
        wall_s: i64,
    ) -> Result<i64, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO gcp_spend_ledger(
                idempotency_key, owner_id, project_id, route, reserved_uusd, state, created_wall_s, profile_id
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'RESERVED', ?6, ?7)",
            params![
                idempotency_key,
                owner_id,
                project_id,
                route,
                max_cost_uusd.0,
                wall_s,
                profile_id,
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(id)
    }

    pub fn record_gcp_spend_settled(
        &mut self,
        idempotency_key: &str,
        owner_id: &str,
        project_id: &str,
        route: &str,
        cost_uusd: MicroUsd,
        wall_s: i64,
    ) -> Result<i64, StoreError> {
        self.record_gcp_spend_settled_for_account(
            DEFAULT_PROFILE_ID,
            idempotency_key,
            owner_id,
            project_id,
            route,
            cost_uusd,
            wall_s,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_gcp_spend_settled_for_account(
        &mut self,
        profile_id: &str,
        idempotency_key: &str,
        owner_id: &str,
        project_id: &str,
        route: &str,
        cost_uusd: MicroUsd,
        wall_s: i64,
    ) -> Result<i64, StoreError> {
        if cost_uusd.0 <= 0 {
            return Err(StoreError::Domain(
                "GCP spend delta must be strictly positive".to_string(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE owner_budgets SET gcp_used_uusd = gcp_used_uusd + ?1 WHERE owner_id = ?2",
            params![cost_uusd.0, owner_id],
        )?;
        if updated == 0 {
            return Err(StoreError::OwnerNotFound(owner_id.to_string()));
        }
        tx.execute(
            "INSERT INTO gcp_spend_ledger(
                idempotency_key, owner_id, project_id, route, reserved_uusd, settled_uusd, state, created_wall_s, settled_wall_s, profile_id
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, 'SETTLED', ?6, ?6, ?7)",
            params![
                idempotency_key,
                owner_id,
                project_id,
                route,
                cost_uusd.0,
                wall_s,
                profile_id,
            ],
        )?;
        let id = tx.last_insert_rowid();
        append_audit_event(
            &tx,
            wall_s,
            "INFO",
            &format!(
                "GCP spend settled ({profile_id} · {owner_id} · {route}): {}",
                cost_uusd.format_usd()
            ),
        )?;
        tx.commit()?;
        Ok(id)
    }

    pub fn record_flow_usage(
        &mut self,
        owner_id: &str,
        video_delta: i64,
        music_delta: i64,
        wall_s: i64,
        note: &str,
    ) -> Result<(), StoreError> {
        if video_delta < 0 || music_delta < 0 || (video_delta == 0 && music_delta == 0) {
            return Err(StoreError::Domain(
                "Flow usage delta must have non-negative values with at least one positive credit"
                    .to_string(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE owner_budgets
             SET flow_video_used = flow_video_used + ?1,
                 flow_music_used = flow_music_used + ?2
             WHERE owner_id = ?3",
            params![video_delta, music_delta, owner_id],
        )?;
        if updated == 0 {
            return Err(StoreError::OwnerNotFound(owner_id.to_string()));
        }
        append_audit_event(
            &tx,
            wall_s,
            "INFO",
            &format!(
                "Flow credits recorded ({owner_id}): +{video_delta} video, +{music_delta} music ({note})"
            ),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_telemetry_cache(
        &mut self,
        source_key: &str,
        observed_wall_s: i64,
        ok: bool,
        payload_json: &str,
        audit_note: Option<&str>,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut stmt = tx.prepare_cached(
            "INSERT INTO live_telemetry_cache(source_key, observed_wall_s, ok, payload_json)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(source_key) DO UPDATE SET
                 observed_wall_s = excluded.observed_wall_s,
                 ok = excluded.ok,
                 payload_json = excluded.payload_json",
        )?;
        stmt.execute(params![
            source_key,
            observed_wall_s,
            i64::from(ok),
            payload_json
        ])?;
        drop(stmt);
        if let Some(note) = audit_note {
            append_audit_event(&tx, observed_wall_s, if ok { "INFO" } else { "WARN" }, note)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_telemetry_batch(
        &mut self,
        items: &[(&str, i64, bool, &str, Option<&str>)],
    ) -> Result<(), StoreError> {
        if items.is_empty() {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO live_telemetry_cache(source_key, observed_wall_s, ok, payload_json)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(source_key) DO UPDATE SET
                     observed_wall_s = excluded.observed_wall_s,
                     ok = excluded.ok,
                     payload_json = excluded.payload_json",
            )?;
            for &(source_key, observed_wall_s, ok, payload_json, _) in items {
                stmt.execute(params![
                    source_key,
                    observed_wall_s,
                    i64::from(ok),
                    payload_json
                ])?;
            }
        }
        for &(_, observed_wall_s, ok, _, audit_note) in items {
            if let Some(note) = audit_note {
                append_audit_event(&tx, observed_wall_s, if ok { "INFO" } else { "WARN" }, note)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn pending_outbox_items(&self, limit: usize) -> Result<Vec<PendingOutboxItem>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT outbox_id, lease_id, effect_kind, payload_json, attempts
             FROM effect_outbox
             WHERE status IN ('PENDING', 'FAILED') AND attempts < 5
             ORDER BY outbox_id ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok(PendingOutboxItem {
                outbox_id: r.get(0)?,
                lease_id: r.get(1)?,
                effect_kind: r.get(2)?,
                payload_json: r.get(3)?,
                attempts: r.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn insert_artifact(
        &mut self,
        artifact_id: &str,
        label: TaintLabel,
        sink: &str,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO artifacts(artifact_id, data_tier, provenance_bits, sink, created_wall_s) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![artifact_id, label.tier.rank(), label.provenance.bits_i64(), sink, wall_s],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn update_artifact_label(
        &mut self,
        artifact_id: &str,
        label: TaintLabel,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE artifacts SET data_tier = ?1, provenance_bits = ?2 WHERE artifact_id = ?3",
            params![label.tier.rank(), label.provenance.bits_i64(), artifact_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn add_lineage(
        &mut self,
        parent_id: &str,
        child_id: &str,
        wall_s: i64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO artifact_lineage(parent_id, child_id, created_wall_s) VALUES (?1, ?2, ?3)",
            params![parent_id, child_id, wall_s],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn read_clock_state(&self) -> Result<(String, u64, u64, i64, bool), StoreError> {
        Ok(self.conn.query_row(
            "SELECT boot_uuid, last_uptime_ns, last_monotonic_ns, last_wall_s, reconciliation_pending FROM ledger_state WHERE id = 1",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, i64>(2)? as u64,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)? != 0,
                ))
            },
        )?)
    }

    fn read_gate_readiness(tx: &rusqlite::Transaction<'_>) -> Result<(bool, bool), StoreError> {
        let mut stmt = tx.prepare_cached(
            "SELECT g.gate_id, g.status 
             FROM gate_audit_seq g 
             INNER JOIN (SELECT gate_id, MAX(seq) AS max_seq FROM gate_audit_seq GROUP BY gate_id) m 
             ON g.gate_id = m.gate_id AND g.seq = m.max_seq",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut passed = std::collections::HashSet::new();
        for row in rows {
            let (gid, st) = row?;
            if st == "PASS" {
                passed.insert(gid);
            }
        }
        let g1_g3 = passed.contains("G1") && passed.contains("G2") && passed.contains("G3");
        let all_12 = (1..=12).all(|n| passed.contains(&format!("G{n}")));
        Ok((g1_g3, all_12))
    }

    /// Expose helper for testing explicit Tier/Provenance raw numbers directly against triggers.
    pub fn try_raw_artifact_insert(
        &mut self,
        artifact_id: &str,
        tier: i64,
        prov: i64,
        wall_s: i64,
    ) -> Result<(), rusqlite::Error> {
        self.conn.execute(
            "INSERT INTO artifacts(artifact_id, data_tier, provenance_bits, sink, created_wall_s) VALUES (?1, ?2, ?3, 'LOCAL_M3', ?4)",
            params![artifact_id, tier, prov, wall_s],
        )?;
        Ok(())
    }

    pub fn try_raw_artifact_update(
        &mut self,
        artifact_id: &str,
        tier: i64,
        prov: i64,
    ) -> Result<(), rusqlite::Error> {
        self.conn.execute(
            "UPDATE artifacts SET data_tier = ?1, provenance_bits = ?2 WHERE artifact_id = ?3",
            params![tier, prov, artifact_id],
        )?;
        Ok(())
    }

    /// Seed deterministic aged rows inside one transaction strictly for `ultra-bench` (M5).
    pub fn seed_aged_bench_data(&mut self, base_wall_s: i64) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for i in 0..10_000i64 {
            tx.execute(
                "INSERT INTO audit_events(wall_s, severity, summary) VALUES (?1, 'INFO', ?2)",
                params![base_wall_s + i, format!("Aged event #{i}")],
            )?;
        }
        for i in 0..1_000i64 {
            let gid = format!("G{}", (i % 12) + 1);
            tx.execute(
                "INSERT INTO gate_audit_seq(gate_id, status, tail_s_unlocked, evidence_summary, detail, verified_wall_s)
                 VALUES (?1, 'PASS', 960, 'verified', 'aged gate row', ?2)",
                params![gid, base_wall_s + i],
            )?;
        }
        for i in 0..200i64 {
            tx.execute(
                "INSERT INTO bench_receipts(receipt_id, model_rev, experiment, kl_divergence, ppl_delta_pct, delta_nll, tier4_passed, tier4_total, created_wall_s)
                 VALUES (?1, 'rev1', 'exp', 0.001, 0.1, 0.01, 22, 22, ?2)",
                params![format!("rec-{i}"), base_wall_s + i],
            )?;
        }
        for i in 0..500i64 {
            tx.execute(
                "INSERT INTO gcp_spend_ledger(idempotency_key, owner_id, project_id, route, reserved_uusd, settled_uusd, state, created_wall_s, settled_wall_s)
                 VALUES (?1, 'TPSExperiments', 'proj', 'batch', 10000, 10000, 'SETTLED', ?2, ?2)",
                params![format!("gcp-aged-{i}"), base_wall_s + i],
            )?;
        }
        tx.execute(
            "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label, verified_subject_id, hardware_key)
             VALUES ('lease-aged-0', 'k-aged-0', 'TPSExperiments', 'GPU', 'G4', 'ACTIVE', 12880, 3600, 960, 16315, ?1, 'aged', ?2, 'VARIANT_GPU/G4/SHAPE_STANDARD')",
            params![base_wall_s, simulation_subject_id(DEFAULT_PROFILE_ID)],
        )?;
        for i in 0..500i64 {
            tx.execute(
                "INSERT INTO effect_outbox(idempotency_key, lease_id, effect_kind, payload_json, status, attempts, created_wall_s, updated_wall_s)
                 VALUES (?1, 'lease-aged-0', 'START_RUNTIME', '{}', 'ACKED', 1, ?2, ?2)",
                params![format!("ob-aged-{i}"), base_wall_s + i],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Seed synthetic `taint` helper without failing on valid states.
    pub fn validate_label_against_sql(
        &mut self,
        tier: DataTier,
        prov: Provenance,
    ) -> Result<(), StoreError> {
        let label = TaintLabel::new(tier, prov);
        label
            .validate()
            .map_err(|e| StoreError::Domain(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pass_all_12_gates(w: &mut LedgerWriter, wall_s: i64) {
        for n in 1..=12 {
            w.record_gate(
                &format!("G{n}"),
                GateStatus::Pass,
                if n <= 3 { Some(960) } else { None },
                "verified",
                "test pass",
                wall_s,
            )
            .unwrap();
        }
    }

    #[test]
    fn stale_or_empty_confirmation_cannot_expand_to_all_leases() {
        let mut w = LedgerWriter::open_in_memory(1_796_000_000).unwrap();
        w.raw_connection().execute_batch(
            "INSERT INTO leases(lease_id,idempotency_key,owner_id,lane,accelerator,state,
             rate_max_mcu_h,ttl_s,tail_s,reserved_mcu,created_wall_s,job_label,
             verified_subject_id,hardware_key) VALUES
             ('gpu','x','TPSExperiments','GPU','G4','RESERVED',12880,3600,960,16315,1796000000,'first',
              printf('%064d', 0),'VARIANT_GPU/G4/SHAPE_STANDARD'),
             ('tpu','y','TPSExperiments','TPU','TPU v5e-1','RESERVED',3554,3600,960,4502,1796000000,'second',
              printf('%064d', 0),'VARIANT_TPU/V5E1/SHAPE_STANDARD')"
        ).unwrap();
        for ids in [
            vec![],
            vec!["gpu".into()],
            vec!["gpu".into(), "gpu".into()],
            vec!["old".into(), "tpu".into()],
        ] {
            assert!(
                w.stop_targets("wrong", &ids, "test", 1_796_000_001)
                    .is_err()
            );
        }
        for query in [
            "SELECT count(*) FROM effect_outbox",
            "SELECT count(*) FROM leases WHERE state != 'RESERVED'",
        ] {
            assert_eq!(
                w.raw_connection()
                    .query_row(query, [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
        let (_, ids, outbox) = w
            .stop_targets(
                "right",
                &["tpu".into(), "gpu".into()],
                "test",
                1_796_000_002,
            )
            .unwrap();
        assert_eq!(ids, ["gpu", "tpu"]);
        assert_eq!(outbox.len(), 2);
    }

    #[test]
    fn ddl_core_invariants_and_no_delete_replace_guards() {
        let mut w = LedgerWriter::open_in_memory(1_796_000_000).unwrap();
        assert_eq!(w.schema_version(), crate::CURRENT_SCHEMA_VERSION);
        pass_all_12_gates(&mut w, 1_796_000_000);

        // 1. P0-1 exact SQLite ceiling CHECK rejects 19,323 for (12880, 1, 5400)
        let under = w.raw_connection().execute(
            "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label, verified_subject_id, hardware_key) 
             VALUES ('l-bad-ceil','k-bad-ceil','TPSExperiments','GPU','G4','RESERVED',12880,1,5400,19323,1796000000,'bad', printf('%064d', 0), 'VARIANT_GPU/G4/SHAPE_STANDARD')",
            [],
        );
        assert!(
            under
                .unwrap_err()
                .to_string()
                .contains("CHECK constraint failed"),
            "SQLite CHECK MUST reject truncated ceiling 19323"
        );

        // 2. Exact 19,324 passes CHECK
        w.raw_connection()
            .execute(
                "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label, verified_subject_id, hardware_key) 
                 VALUES ('l-ok-ceil','k-ok-ceil','TPSExperiments','GPU','G4','RESERVED',12880,1,5400,19324,1796000000,'ok', printf('%064d', 0), 'VARIANT_GPU/G4/SHAPE_STANDARD')",
                [],
            )
            .unwrap();

        // 3. Unique partial index leases_one_active_per_lane blocks second GPU lease
        let dup_gpu = w.raw_connection().execute(
            "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label, verified_subject_id, hardware_key) 
             VALUES ('l-gpu-2','k-gpu-2','TPSExperiments','GPU','L4','RESERVED',2588,600,960,1122,1796000000,'dup', printf('%064d', 0), 'VARIANT_GPU/G4/SHAPE_STANDARD')",
            [],
        );
        assert!(
            dup_gpu
                .unwrap_err()
                .to_string()
                .contains("UNIQUE constraint failed"),
            "leases_one_active_per_lane must block second active GPU"
        );

        // 4. Combined rate trigger blocks G4 (12880) + TPU v6e-1 (7004) = 19884 > 18000
        let over_rate = w.raw_connection().execute(
            "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label, verified_subject_id, hardware_key) 
             VALUES ('l-tpu-v6e','k-tpu-v6e','TPSExperiments','TPU','TPU v6e-1','RESERVED',7004,600,960,3036,1796000000,'burst', printf('%064d', 0), 'VARIANT_TPU/V6E1/SHAPE_STANDARD')",
            [],
        );
        assert!(
            over_rate
                .unwrap_err()
                .to_string()
                .contains("combined surged rate"),
            "combined rate trigger must block 19884 > 18000"
        );

        // 5. INSERT OR REPLACE blocked by BEFORE DELETE trigger on leases
        let replace_attempt = w.raw_connection().execute(
            "INSERT OR REPLACE INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label, verified_subject_id, hardware_key) 
             VALUES ('l-ok-ceil','k-ok-ceil','TPSExperiments','GPU','G4','RELEASED',12880,1,5400,19324,1796000000,'hijack', printf('%064d', 0), 'VARIANT_GPU/G4/SHAPE_STANDARD')",
            [],
        );
        assert!(
            replace_attempt.is_err(),
            "INSERT OR REPLACE on leases must be blocked"
        );

        // 6. cs_monotone blocks jumping RESERVED -> RELEASED directly
        let bad_jump = w.raw_connection().execute(
            "UPDATE leases SET state = 'RELEASED', release_confirmed_wall_s = 1796000010, settled_wall_s = 1796002000 WHERE lease_id = 'l-ok-ceil'",
            [],
        );
        assert!(
            bad_jump.is_err(),
            "cs_monotone must reject RESERVED -> RELEASED"
        );

        // 7. Immutable audit_events rejects UPDATE and DELETE
        assert!(
            w.raw_connection()
                .execute("UPDATE audit_events SET summary = 'tampered'", [])
                .is_err()
        );
        assert!(
            w.raw_connection()
                .execute("DELETE FROM audit_events", [])
                .is_err()
        );

        // 8. bench_receipts generated verdict matches Exp 12 FAIL and Turbo v3 PASS
        let exp12 = BenchReceipt {
            receipt_id: "r-exp12".into(),
            model_rev: "c9d02830".into(),
            experiment: "NVFP4 L20-23".into(),
            kl_divergence: 0.0021,
            ppl_delta_pct: 0.532,
            delta_nll: 0.03,
            tier4_passed: 21,
            tier4_total: 22,
        };
        assert_eq!(
            w.record_bench_receipt(&exp12, 1_796_000_005).unwrap(),
            "FAIL"
        );

        let ok = BenchReceipt {
            receipt_id: "r-v3".into(),
            model_rev: "fcc1d88".into(),
            experiment: "Turbo v3".into(),
            kl_divergence: 0.0012,
            ppl_delta_pct: 0.14,
            delta_nll: 0.01,
            tier4_passed: 22,
            tier4_total: 22,
        };
        assert_eq!(w.record_bench_receipt(&ok, 1_796_000_006).unwrap(), "PASS");

        // 9. GCP ceiling trigger enforces $36.00 (36,000,000 uUSD)
        w.reserve_gcp_spend(
            "g1",
            "mag-collector",
            "p1",
            "batch",
            MicroUsd(36_000_000),
            1_796_000_010,
        )
        .unwrap();
        assert!(
            w.reserve_gcp_spend("g2", "spice-pdf", "p2", "batch", MicroUsd(1), 1_796_000_011)
                .is_err()
        );
    }

    #[test]
    fn exhaustive_9216_rust_vs_sqlite_taint_parity_and_descendant_guard() {
        let mut w = LedgerWriter::open_in_memory(1_796_000_000).unwrap();
        let states = TaintLabel::all_raw_states();
        assert_eq!(states.len(), 96);

        // Verify all 9,216 transitions (96 x 96) agree 100% between Rust and SQLite triggers!
        let mut checked = 0usize;
        for (i, &from) in states.iter().enumerate() {
            let aid = format!("a-{i}");
            let rust_valid_from = from.validate().is_ok();
            let sql_insert = w.try_raw_artifact_insert(
                &aid,
                from.tier.rank(),
                from.provenance.bits_i64(),
                1_796_000_000,
            );
            assert_eq!(
                sql_insert.is_ok(),
                rust_valid_from,
                "insert mismatch for {from:?}"
            );

            for &to in &states {
                checked += 1;
                if !rust_valid_from {
                    assert!(TaintLabel::validate_transition(from, to).is_err());
                    continue;
                }
                let rust_ok = TaintLabel::validate_transition(from, to).is_ok();
                // Use a savepoint so each transition starts cleanly from `from`.
                w.raw_connection()
                    .execute_batch("SAVEPOINT sp_taint;")
                    .unwrap();
                let sql_ok = w
                    .try_raw_artifact_update(&aid, to.tier.rank(), to.provenance.bits_i64())
                    .is_ok();
                w.raw_connection()
                    .execute_batch("ROLLBACK TO sp_taint; RELEASE sp_taint;")
                    .unwrap();
                assert_eq!(
                    sql_ok, rust_ok,
                    "Rust vs SQLite mismatch on art_no_launder: {from:?} -> {to:?}"
                );
            }
        }
        assert_eq!(checked, 9_216);

        // P0/2.7 critical missing case: parent reclassification leaving under-classified child MUST fail!
        w.insert_artifact(
            "parent-clean",
            TaintLabel::new(DataTier::T2Public, Provenance::NONE),
            "COLAB",
            1_796_000_001,
        )
        .unwrap();
        w.insert_artifact(
            "child-clean",
            TaintLabel::new(DataTier::T2Public, Provenance::INKLING),
            "OPEN_WEIGHTS",
            1_796_000_002,
        )
        .unwrap();
        w.add_lineage("parent-clean", "child-clean", 1_796_000_003)
            .unwrap();

        // Attempting to taint parent with GOOGLE_AI while child lacks GOOGLE_AI MUST be blocked!
        let reclassify = w.update_artifact_label(
            "parent-clean",
            TaintLabel::new(DataTier::T2Public, Provenance::GOOGLE_AI),
        );
        assert!(
            reclassify.is_err(),
            "art_no_launder MUST reject parent reclassification that under-classifies an existing child"
        );
    }

    #[test]
    fn live_telemetry_cache_flow_and_gcp_settled_writers_roundtrip() {
        let mut w = LedgerWriter::open_in_memory(1_796_000_000).unwrap();
        let agy_view = ultra_contract::AgyQuotaView {
            observed_wall_s: Some(1_796_000_010),
            cli_version: "1.5.30".into(),
            ok: true,
            summary_label: "Gemini 93% 5h · 87% 7d | 3P 100%".into(),
            buckets: vec![ultra_contract::AgyQuotaBucketView {
                id: "gemini-5h".into(),
                group: "Gemini Models".into(),
                window: "5h".into(),
                remaining_pct: 93,
                reset_iso: Some("2026-12-13T13:37:58Z".into()),
            }],
            error: None,
        };
        let payload = serde_json::to_string(&agy_view).unwrap();
        w.upsert_telemetry_cache(
            "agy_quota",
            1_796_000_010,
            true,
            &payload,
            Some("Live Agy synced"),
        )
        .unwrap();
        w.record_flow_usage("TPSExperiments", 25, 10, 1_796_000_020, "veo clip")
            .unwrap();
        assert!(
            w.record_flow_usage("TPSExperiments", -1, 0, 1_796_000_021, "bad")
                .is_err()
        );
        assert!(
            w.record_flow_usage("nonexistent", 1, 0, 1_796_000_021, "bad")
                .is_err()
        );

        w.record_gcp_spend_settled(
            "gcp-settle-1",
            "TPSExperiments",
            "my-ai-searcher-1681174227601",
            "batch",
            MicroUsd(250_000),
            1_796_000_030,
        )
        .unwrap();

        let snap = crate::snapshot::read_snapshot_from_conn(
            w.raw_connection(),
            1,
            1_796_000_035,
            true,
            ultra_contract::DoctorReport {
                checked_wall_s: 1_796_000_035,
                all_passed: true,
                mac_loopback_ok: true,
                checks: vec![],
            },
            std::time::Instant::now(),
        )
        .unwrap();
        assert_eq!(
            snap.allowances.coding_window_label,
            "Gemini 93% 5h · 87% 7d | 3P 100%"
        );
        assert_eq!(snap.allowances.flow_video_used.0, 25);
        assert_eq!(snap.allowances.flow_music_used.0, 10);
        assert_eq!(snap.allowances.gcp_spent_uusd.0, 250_000);
        assert_eq!(snap.agy_quota.unwrap().buckets[0].remaining_pct, 93);
    }

    #[test]
    fn multi_account_isolation_triggers_agy_cache_and_duplicate_subject_guard() {
        let t0 = 1_797_000_000i64;
        let mut w = LedgerWriter::open_in_memory(t0).unwrap();
        let accounts = w.list_accounts().unwrap();
        assert_eq!(accounts.len(), 2);
        assert_eq!(accounts[0].profile_id, "per");
        assert_eq!(accounts[0].alias, "Personal");
        assert_eq!(accounts[0].short_code, "PER");
        assert_eq!(accounts[1].profile_id, "lsc");
        assert_eq!(accounts[1].alias, "LSC");
        assert_eq!(accounts[1].short_code, "LSC");
        assert_eq!(accounts[1].keychain_service, "ultra-cockpit.colab");
        assert_eq!(accounts[1].keychain_account, "lsc");

        // One GPU lane, one TPU lane and one 18,000 mCU/h cap over both accounts (D6, 6A).
        pass_all_12_gates(&mut w, t0);
        w.record_balance_refresh_for_account("per", MilliCu(1_400_000), t0, 10)
            .unwrap();
        w.record_balance_refresh_for_account("lsc", MilliCu(1_000_000), t0, 10)
            .unwrap();
        let admit = |w: &mut LedgerWriter, profile: &str, id: &str, acc, wall_s| {
            w.admit_lease_for_account(
                &AdmissionPolicy::default(),
                profile,
                &format!("idem-{id}"),
                id,
                "TPSExperiments",
                acc,
                Seconds(1_800),
                None,
                "multi-account",
                None,
                wall_s,
            )
            .unwrap()
        };
        let (l_per, dec_per) = admit(
            &mut w,
            "per",
            "lease-per-gpu",
            Accelerator::G4Blackwell,
            t0 + 1,
        );
        assert!(l_per.is_some() && dec_per.allowed);

        // The second account gets a clean rejection, not a raw trigger error.
        let (l_lsc, dec_lsc) = admit(
            &mut w,
            "lsc",
            "lease-lsc-gpu",
            Accelerator::G4Blackwell,
            t0 + 2,
        );
        assert!(l_lsc.is_none() && !dec_lsc.allowed);
        assert!(
            dec_lsc
                .reasons
                .iter()
                .any(|r| matches!(r, ultra_domain::AdmissionBlockReason::LaneOccupied { .. }))
        );
        let (_, over) = admit(&mut w, "lsc", "lease-lsc-v6e", Accelerator::TpuV6e1, t0 + 3);
        assert!(
            over.reasons
                .contains(&ultra_domain::AdmissionBlockReason::CombinedRateExceeded {
                    combined_mcu_h: MilliCu(19_884),
                    cap_mcu_h: MilliCu(18_000),
                })
        );
        // 12,880 + 3,554 = 16,434 mCU/h fits under the global cap.
        let (l_tpu, dec_tpu) = admit(&mut w, "lsc", "lease-lsc-tpu", Accelerator::TpuV5e1, t0 + 4);
        assert!(l_tpu.is_some(), "{:?}", dec_tpu.reasons);

        // Independent $36.00 GCP ceiling per account ($72 total fleet).
        w.reserve_gcp_spend_for_account(
            "per",
            "gcp-per-full",
            "mag-collector",
            "proj-per",
            "batch",
            MicroUsd(36_000_000),
            t0 + 5,
        )
        .unwrap();
        w.reserve_gcp_spend_for_account(
            "lsc",
            "gcp-lsc-full",
            "mag-collector",
            "proj-lsc",
            "batch",
            MicroUsd(36_000_000),
            t0 + 6,
        )
        .unwrap();
        assert!(
            w.reserve_gcp_spend_for_account(
                "lsc",
                "gcp-lsc-over",
                "mag-collector",
                "proj-lsc",
                "batch",
                MicroUsd(1),
                t0 + 7,
            )
            .is_err()
        );

        // Decision 3A: live active + cached inactive agy snapshot preserved across account switch.
        let agy_per = ultra_contract::AgyQuotaView {
            observed_wall_s: Some(t0 + 10),
            cli_version: "1.5.31".into(),
            ok: true,
            summary_label: "Gemini 90% 5h · 80% 7d".into(),
            buckets: vec![],
            error: None,
        };
        let active_id = w
            .upsert_active_agy_quota(t0 + 10, true, &serde_json::to_string(&agy_per).unwrap())
            .unwrap();
        assert_eq!(active_id, "per");
        w.set_active_agy_account("lsc", t0 + 20).unwrap();
        let agy_lsc = ultra_contract::AgyQuotaView {
            observed_wall_s: Some(t0 + 30),
            cli_version: "1.5.31".into(),
            ok: true,
            summary_label: "Gemini 100% 5h · 100% 7d".into(),
            buckets: vec![],
            error: None,
        };
        let active_id2 = w
            .upsert_active_agy_quota(t0 + 30, true, &serde_json::to_string(&agy_lsc).unwrap())
            .unwrap();
        assert_eq!(active_id2, "lsc");

        // Record two distinct Colab subjects and verify combined fleet CU (1400 + 1000 = 2400 CU).
        let mk_check = |sub: char, balance_mcu: i64| ultra_contract::ColabCheck {
            checked_wall_s: t0 + 40,
            auth: ultra_contract::ColabAuth::Oauth,
            account_id: Some(sub.to_string().repeat(64)),
            stage: ultra_contract::ColabStage::Usage,
            issue: None,
            reading: Some(ultra_contract::AccountReading {
                observed_wall_s: t0 + 40,
                balance_mcu: MilliCu(balance_mcu),
                rate_mcu_h: MilliCu::ZERO,
                active_assignments: 0,
            }),
            inventory: Default::default(),
        };
        w.record_colab_check_for_profile("per", &mk_check('a', 1_400_000))
            .unwrap();
        w.record_colab_check_for_profile("lsc", &mk_check('b', 1_000_000))
            .unwrap();

        let snap = crate::snapshot::read_snapshot_from_conn(
            w.raw_connection(),
            1,
            t0 + 45,
            true,
            ultra_contract::DoctorReport {
                checked_wall_s: t0 + 45,
                all_passed: true,
                mac_loopback_ok: true,
                checks: vec![],
            },
            std::time::Instant::now(),
        )
        .unwrap();
        assert_eq!(snap.accounts.len(), 2);
        assert_eq!(snap.allowances.colab_available_mcu, MilliCu(2_400_000));
        assert_eq!(snap.allowances.gcp_active_cap_uusd, MicroUsd(72_000_000));
        assert_eq!(snap.allowances.flow_video_cap.0, 19_000);
        assert_eq!(snap.allowances.flow_music_cap.0, 58_000);
        assert_eq!(snap.max_combined_rate_mcu_h, MilliCu(18_000));
        assert_eq!(snap.combined_rate_mcu_h, MilliCu(16_434));
        // Inactive per agy snapshot was preserved!
        let per_agy = snap.accounts[0].agy.as_ref().unwrap();
        assert!(!per_agy.is_active_cli_account);
        assert_eq!(per_agy.observed_wall_s, Some(t0 + 10));
        assert_eq!(
            per_agy.quota.as_ref().unwrap().summary_label,
            "Gemini 90% 5h · 80% 7d"
        );
        let lsc_agy = snap.accounts[1].agy.as_ref().unwrap();
        assert!(lsc_agy.is_active_cli_account);
        assert_eq!(lsc_agy.observed_wall_s, Some(t0 + 30));

        // Duplicate Google subject guard: if LSC authenticates as subject 'a', NEVER double-count!
        w.record_colab_check_for_profile("lsc", &mk_check('a', 1_400_000))
            .unwrap();
        let dup_snap = crate::snapshot::read_snapshot_from_conn(
            w.raw_connection(),
            2,
            t0 + 50,
            true,
            ultra_contract::DoctorReport {
                checked_wall_s: t0 + 50,
                all_passed: true,
                mac_loopback_ok: true,
                checks: vec![],
            },
            std::time::Instant::now(),
        )
        .unwrap();
        assert_eq!(dup_snap.accounts[1].duplicate_of_profile_id.as_deref(), Some("per"));
        assert_eq!(dup_snap.allowances.colab_available_mcu, MilliCu(1_400_000));
    }

    #[test]
    fn agy_quota_attribution_matches_verified_email_and_never_contaminates_personal() {
        let t0 = 1_797_800_000i64;
        let mut w = LedgerWriter::open_in_memory(t0).unwrap();
        let per_email = "a".repeat(64);
        let lsc_email = "b".repeat(64);
        let other_email = "c".repeat(64);

        let agy_lsc = ultra_contract::AgyQuotaView {
            observed_wall_s: Some(t0 + 10),
            cli_version: "1.6.1".into(),
            ok: true,
            summary_label: "Gemini 95% 5h · 74% 7d | 3P 100%".into(),
            buckets: vec![],
            error: None,
        };
        let agy_lsc_json = serde_json::to_string(&agy_lsc).unwrap();

        // Before accounts report verified email hashes, fail closed (never blame `per`).
        assert_eq!(
            w.upsert_agy_quota_with_identity(Some(&lsc_email), t0 + 10, true, &agy_lsc_json)
                .unwrap(),
            AgyAttributionOutcome::AwaitingAccountIdentity
        );
        let (active0, map0) = w.read_account_agy_cache().unwrap();
        assert_eq!(active0, None);
        assert!(map0.get("per").and_then(|s| s.quota.as_ref()).is_none());

        // Populate verified email hashes for Personal and LSC.
        w.update_account_email_hash("per", &per_email).unwrap();
        w.update_account_email_hash("lsc", &lsc_email).unwrap();

        // LSC agy poll auto-matches LSC, leaving Personal clean!
        assert_eq!(
            w.upsert_agy_quota_with_identity(Some(&lsc_email), t0 + 20, true, &agy_lsc_json)
                .unwrap(),
            AgyAttributionOutcome::Matched {
                profile_id: "lsc".into(),
                auto_switched: true
            }
        );
        let snap1 = crate::snapshot::read_snapshot_from_conn(
            w.raw_connection(),
            1,
            t0 + 25,
            true,
            ultra_contract::DoctorReport {
                checked_wall_s: t0 + 25,
                all_passed: true,
                mac_loopback_ok: true,
                checks: vec![],
            },
            std::time::Instant::now(),
        )
        .unwrap();
        let per1 = snap1.accounts[0].agy.as_ref().unwrap();
        let lsc1 = snap1.accounts[1].agy.as_ref().unwrap();
        assert!(!per1.is_active_cli_account);
        assert!(per1.quota.is_none());
        assert!(lsc1.is_active_cli_account);
        assert_eq!(
            lsc1.quota.as_ref().unwrap().summary_label,
            "Gemini 95% 5h · 74% 7d | 3P 100%"
        );

        // Guard refuses tagging Personal while agy CLI is signed into LSC.
        let mismatch = w.check_agy_account_match("per", &lsc_email).unwrap();
        assert!(mismatch.is_err());
        assert!(mismatch.unwrap_err().contains("LSC"));
        assert!(w.check_agy_account_match("lsc", &lsc_email).unwrap().is_ok());

        // Switching agy CLI to Personal auto-matches Personal and preserves LSC's verified cache.
        let agy_per = ultra_contract::AgyQuotaView {
            observed_wall_s: Some(t0 + 30),
            cli_version: "1.6.1".into(),
            ok: true,
            summary_label: "Gemini 100% 5h · 98% 7d | 3P 100%".into(),
            buckets: vec![],
            error: None,
        };
        assert_eq!(
            w.upsert_agy_quota_with_identity(
                Some(&per_email),
                t0 + 30,
                true,
                &serde_json::to_string(&agy_per).unwrap()
            )
            .unwrap(),
            AgyAttributionOutcome::Matched {
                profile_id: "per".into(),
                auto_switched: true
            }
        );
        let (active2, map2) = w.read_account_agy_cache().unwrap();
        assert_eq!(active2.as_deref(), Some("per"));
        assert!(map2["per"].is_active_cli_account);
        assert_eq!(
            map2["per"].quota.as_ref().unwrap().summary_label,
            "Gemini 100% 5h · 98% 7d | 3P 100%"
        );
        assert!(!map2["lsc"].is_active_cli_account);
        assert_eq!(
            map2["lsc"].quota.as_ref().unwrap().summary_label,
            "Gemini 95% 5h · 74% 7d | 3P 100%"
        );

        // Unenrolled 3rd account fails closed without overwriting Personal or LSC cached quotas.
        assert_eq!(
            w.upsert_agy_quota_with_identity(Some(&other_email), t0 + 40, true, &agy_lsc_json)
                .unwrap(),
            AgyAttributionOutcome::UnmatchedAccount
        );
        let (active3, map3) = w.read_account_agy_cache().unwrap();
        assert_eq!(active3, None);
        assert!(!map3["per"].is_active_cli_account);
        assert!(!map3["lsc"].is_active_cli_account);
        assert_eq!(
            map3["per"].quota.as_ref().unwrap().summary_label,
            "Gemini 100% 5h · 98% 7d | 3P 100%"
        );
        assert_eq!(
            map3["lsc"].quota.as_ref().unwrap().summary_label,
            "Gemini 95% 5h · 74% 7d | 3P 100%"
        );
    }
}
