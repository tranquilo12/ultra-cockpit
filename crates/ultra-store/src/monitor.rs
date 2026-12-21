//! Per-account Colab observation persistence and read-only monitor projections.
//! Each account observation and its optional inventory are one atomic event scoped by `profile_id`.
//! Legacy leases without a verified Google subject keep their reservations local.
use crate::{LedgerWriter, StoreError};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use ultra_contract::{
    ColabAuth, ColabCheck, ColabMonitor, DEFAULT_PROFILE_ID, LeaseView, ManualBalance,
};
use ultra_domain::MilliCu;

pub(crate) fn auth_key(auth: ColabAuth) -> &'static str {
    match auth {
        ColabAuth::Oauth => "oauth",
        ColabAuth::Adc => "adc",
        ColabAuth::Invalid => "invalid",
    }
}

pub(crate) fn parse_auth_key(raw: &str) -> ColabAuth {
    match raw {
        "oauth" => ColabAuth::Oauth,
        "adc" => ColabAuth::Adc,
        _ => ColabAuth::Invalid,
    }
}

/// Refuse an observation that contradicts itself.
pub(crate) fn validate_colab_check(check: &ColabCheck) -> Result<(), StoreError> {
    if check.issue.is_some() == check.reading.is_some()
        || check.checked_wall_s <= 0
        || check
            .account_id
            .as_ref()
            .is_some_and(|id| id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()))
        || check.reading.as_ref().is_some_and(|r| {
            check.account_id.is_none()
                || check.auth == ColabAuth::Invalid
                || r.balance_mcu.0 < 0
                || r.rate_mcu_h.0 < 0
                || r.observed_wall_s != check.checked_wall_s
        })
        || (check.account_id.is_none() && check.inventory != Default::default())
    {
        return Err(StoreError::Domain("Invalid Colab observation".into()));
    }
    Ok(())
}

/// Append one observation and bind its Google account to the profile, inside the transaction of
/// the caller.
pub(crate) fn insert_colab_check_in(
    tx: &Transaction<'_>,
    profile_id: &str,
    check: &ColabCheck,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO colab_checks (auth, account_id, checked_wall_s, success, payload, profile_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            auth_key(check.auth),
            check.account_id,
            check.checked_wall_s,
            check.reading.is_some(),
            serde_json::to_string(check)?,
            profile_id,
        ],
    )?;
    if let Some(ref subject_id) = check.account_id {
        tx.execute(
            "UPDATE accounts SET verified_subject_id = ?1 WHERE profile_id = ?2",
            params![subject_id, profile_id],
        )?;
    }
    Ok(())
}

impl LedgerWriter {
    pub fn record_colab_check(&mut self, check: &ColabCheck) -> Result<(), StoreError> {
        self.record_colab_check_for_profile(DEFAULT_PROFILE_ID, check)
    }

    pub fn record_colab_check_for_profile(
        &mut self,
        profile_id: &str,
        check: &ColabCheck,
    ) -> Result<(), StoreError> {
        validate_colab_check(check)?;
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        insert_colab_check_in(&tx, profile_id, check)?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_manual_balance(
        &mut self,
        balance: MilliCu,
        observed: i64,
    ) -> Result<(), StoreError> {
        self.record_manual_balance_for_profile(DEFAULT_PROFILE_ID, balance, observed)
    }

    pub fn record_manual_balance_for_profile(
        &mut self,
        profile_id: &str,
        balance: MilliCu,
        observed: i64,
    ) -> Result<(), StoreError> {
        if balance.0 < 0 || observed <= 0 {
            return Err(StoreError::Domain("Invalid manual balance".into()));
        }
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM accounts WHERE profile_id = ?1)",
            params![profile_id],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(StoreError::Domain(format!("Unknown account profile: {profile_id}")));
        }
        tx.execute(
            "INSERT INTO account_colab_manual(profile_id, balance_mcu, observed_wall_s)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(profile_id) DO UPDATE SET
                 balance_mcu = excluded.balance_mcu,
                 observed_wall_s = excluded.observed_wall_s",
            params![profile_id, balance.0, observed],
        )?;
        if profile_id == DEFAULT_PROFILE_ID {
            tx.execute(
                "INSERT INTO colab_manual VALUES (1, ?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET balance_mcu=excluded.balance_mcu, observed_wall_s=excluded.observed_wall_s",
                params![balance.0, observed],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn read_monitor(
    conn: &Connection,
    now: i64,
    max_age_s: u64,
    leases: &[LeaseView],
    unresolved: bool,
) -> Result<ColabMonitor, StoreError> {
    read_monitor_for_profile(conn, DEFAULT_PROFILE_ID, now, max_age_s, leases, unresolved)
}

pub(crate) fn read_monitor_for_profile(
    conn: &Connection,
    profile_id: &str,
    now: i64,
    max_age_s: u64,
    leases: &[LeaseView],
    unresolved: bool,
) -> Result<ColabMonitor, StoreError> {
    let has_account_state: bool = conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='account_ledger_state')",
        )?
        .query_row([], |r| r.get(0))?;
    let (pending_mcu, has_expiring): (i64, bool) = if has_account_state {
        conn.query_row(
            "SELECT unsettled_delayed_charges_mcu, expiring_tranche_mcu > 0
             FROM account_ledger_state WHERE profile_id = ?1",
            params![profile_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or((0, false))
    } else {
        conn.query_row(
            "SELECT unsettled_delayed_charges_mcu, expiring_tranche_mcu > 0 FROM ledger_state WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
    };

    let mut view = ColabMonitor {
        stale: true,
        max_age_s,
        local_reserved_mcu: MilliCu(
            leases
                .iter()
                .filter(|l| l.account_id == profile_id)
                .fold(0_i64, |sum, l| sum.saturating_add(l.reserved_mcu.0)),
        ),
        pending_mcu: MilliCu(pending_mcu),
        ..Default::default()
    };

    if !conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='colab_checks')",
        )?
        .query_row([], |r| r.get::<_, bool>(0))?
    {
        return Ok(view);
    }

    let has_account_manual: bool = conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='account_colab_manual')",
        )?
        .query_row([], |r| r.get(0))?;
    view.manual = if has_account_manual {
        conn.query_row(
            "SELECT balance_mcu, observed_wall_s FROM account_colab_manual WHERE profile_id = ?1",
            params![profile_id],
            |r| {
                Ok(ManualBalance {
                    balance_mcu: MilliCu(r.get(0)?),
                    observed_wall_s: r.get(1)?,
                })
            },
        )
        .optional()?
    } else if profile_id == DEFAULT_PROFILE_ID {
        conn.query_row(
            "SELECT balance_mcu, observed_wall_s FROM colab_manual WHERE id=1",
            [],
            |r| {
                Ok(ManualBalance {
                    balance_mcu: MilliCu(r.get(0)?),
                    observed_wall_s: r.get(1)?,
                })
            },
        )
        .optional()?
    } else {
        None
    };

    let Some(payload) = conn
        .query_row(
            "SELECT payload FROM colab_checks WHERE profile_id = ?1 ORDER BY seq DESC LIMIT 1",
            params![profile_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(view);
    };
    let check: ColabCheck = serde_json::from_str(&payload)?;
    let auth = auth_key(check.auth);
    // An identity failure can show history only as an explicitly labelled previous account.
    view.history_account_id = conn
        .query_row(
            "SELECT account_id FROM colab_checks
             WHERE profile_id = ?1 AND auth = ?2 AND account_id IS NOT NULL
             ORDER BY seq DESC LIMIT 1",
            params![profile_id, auth],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = &view.history_account_id {
        let mut stmt = conn.prepare_cached(
            "SELECT payload FROM colab_checks
             WHERE profile_id = ?1 AND auth = ?2 AND account_id = ?3 AND success = 1
             ORDER BY seq DESC LIMIT 8",
        )?;
        let rows = stmt.query_map(params![profile_id, auth, id], |r| r.get::<_, String>(0))?;
        for row in rows {
            if let Some(reading) = serde_json::from_str::<ColabCheck>(&row?)?.reading {
                view.history.push(reading);
            }
        }
    }
    let account_leases_empty = !leases.iter().any(|l| l.account_id == profile_id);
    if let Some(r) = &check.reading {
        view.stale =
            now < r.observed_wall_s || now.saturating_sub(r.observed_wall_s) as u64 > max_age_s;
        if !view.stale
            && !unresolved
            && account_leases_empty
            && view.pending_mcu.0 == 0
            && !has_expiring
            && r.rate_mcu_h.0 > 0
        {
            let spendable = (r.balance_mcu.0 - MilliCu::SOFT_FLOOR.0).max(0);
            view.estimated_minutes =
                i64::try_from(i128::from(spendable) * 60 / i128::from(r.rate_mcu_h.0)).ok();
        }
    }
    view.check = Some(check);
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MIGRATIONS, OpenMode, migrations::sha256_hex};
    use ultra_contract::{AccountReading, ColabStage};

    #[test]
    fn upgrade_v3_restart_and_manual_values_preserve_unresolved_work() {
        let dir = std::env::temp_dir().join(format!(
            "ultra-r1-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("ledger.db");
        {
            let conn = Connection::open(&path).unwrap();
            for m in &MIGRATIONS[..3] {
                conn.execute_batch(m.sql).unwrap();
                conn.execute(
                    "INSERT INTO schema_migrations VALUES (?1,?2,?3,1)",
                    params![m.version, m.name, sha256_hex(m.sql)],
                )
                .unwrap();
            }
            conn.execute_batch("INSERT INTO ledger_state(id,observed_balance_mcu,balance_observed_wall_s,
                colab_balance_recorded,reconciliation_pending) VALUES(1,999000,5,1,1);
                INSERT INTO owner_budgets(owner_id,colab_limit_mcu,gcp_limit_uusd,flow_video_limit,flow_music_limit)
                VALUES('project',6000,0,0,0);
                INSERT INTO leases (lease_id,idempotency_key,owner_id,lane,accelerator,state,rate_max_mcu_h,
                  ttl_s,tail_s,reserved_mcu,created_wall_s,job_label)
                VALUES('lease','key','project','GPU','G4','UNKNOWN',1000,60,960,4000,1,'test');
                INSERT INTO effect_outbox(idempotency_key,lease_id,effect_kind,payload_json,created_wall_s,updated_wall_s)
                VALUES('effect','lease','RECONCILE_RUNTIME','{}',2,2);").unwrap();
        }
        {
            let mut writer = LedgerWriter::open_file(&path, OpenMode::ExistingOnly, 10).unwrap();
            assert_eq!(writer.schema_version(), crate::CURRENT_SCHEMA_VERSION);
            let quarantined: (bool, bool) = writer
                .raw_connection()
                .query_row(
                    "SELECT l.quarantined, s.reconciliation_pending
                     FROM leases l, ledger_state s",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(quarantined, (true, true));
            let old = read_monitor(writer.raw_connection(), 10, 900, &[], true).unwrap();
            assert!(old.history.is_empty() && old.manual.is_none());
            writer.record_manual_balance(MilliCu(50), 10).unwrap();
            writer
                .record_colab_check(&ColabCheck {
                    auth: ColabAuth::Oauth,
                    account_id: Some("b".repeat(64)),
                    checked_wall_s: 11,
                    stage: ColabStage::Usage,
                    issue: None,
                    inventory: Default::default(),
                    reading: Some(AccountReading {
                        observed_wall_s: 11,
                        balance_mcu: MilliCu(450000),
                        rate_mcu_h: MilliCu(9000),
                        active_assignments: 0,
                    }),
                })
                .unwrap();
        }
        {
            let mut writer = LedgerWriter::open_file(&path, OpenMode::ExistingOnly, 5000).unwrap();
            assert!(writer.auto_finalize_settled_leases(5000, 1200).is_err());
            assert!(
                writer
                    .clear_reconciliation_flag(5000, "active count zero")
                    .is_err()
            );
            assert_eq!(writer.pending_outbox_items(10).unwrap()[0].attempts, 0);
            let view = read_monitor(writer.raw_connection(), 5000, 900, &[], true).unwrap();
            assert_eq!(view.manual.unwrap().balance_mcu, MilliCu(50));
            assert_eq!(view.history[0].balance_mcu, MilliCu(450000));
            assert!(view.stale && view.estimated_minutes.is_none());
            assert_eq!(
                writer
                    .raw_connection()
                    .query_row("SELECT state FROM leases", [], |r| r.get::<_, String>(0))
                    .unwrap(),
                "UNKNOWN"
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
