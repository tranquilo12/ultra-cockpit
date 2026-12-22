use rusqlite::{Connection, OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};
use ultra_domain::verified_rev21_plan;

use crate::{LedgerKind, StoreError, append_audit_event};

/// Highest schema version that this build can read and write.
pub const CURRENT_SCHEMA_VERSION: i64 = 8;

pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub sql: &'static str,
}

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "0001_initial",
        sql: include_str!("../migrations/0001_initial.sql"),
    },
    Migration {
        version: 2,
        name: "0002_live_telemetry",
        sql: include_str!("../migrations/0002_live_telemetry.sql"),
    },
    Migration {
        version: 3,
        name: "0003_frontier_indexes",
        sql: include_str!("../migrations/0003_frontier_indexes.sql"),
    },
    Migration {
        version: 4,
        name: "0004_colab_monitor",
        sql: include_str!("../migrations/0004_colab_monitor.sql"),
    },
    Migration {
        version: 5,
        name: "0005_multi_account",
        sql: include_str!("../migrations/0005_multi_account.sql"),
    },
    Migration {
        version: 6,
        name: "0006_runtime_control",
        sql: include_str!("../migrations/0006_runtime_control.sql"),
    },
    Migration {
        version: 7,
        name: "0007_agy_account_identity",
        sql: include_str!("../migrations/0007_agy_account_identity.sql"),
    },
    Migration {
        version: 8,
        name: "0008_gce_compute",
        sql: include_str!("../migrations/0008_gce_compute.sql"),
    },
];

pub fn sha256_hex(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    hex::encode(hasher.finalize())
}

/// Kind of an already seeded ledger, or `None` for a new database.
///
/// Every ledger from before schema version 6 is a production ledger.
pub(crate) fn stored_ledger_kind(conn: &Connection) -> Result<Option<LedgerKind>, StoreError> {
    let has_state: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='ledger_state')",
        [],
        |r| r.get(0),
    )?;
    if !has_state {
        return Ok(None);
    }
    let has_column: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('ledger_state') WHERE name='ledger_kind')",
        [],
        |r| r.get(0),
    )?;
    let sql = if has_column {
        "SELECT ledger_kind FROM ledger_state WHERE id = 1"
    } else {
        "SELECT 'production' FROM ledger_state WHERE id = 1"
    };
    let Some(text) = conn
        .query_row(sql, [], |r| r.get::<_, String>(0))
        .optional()?
    else {
        return Ok(None);
    };
    LedgerKind::parse(&text)
        .map(Some)
        .ok_or_else(|| StoreError::Domain(format!("unknown ledger_kind in db: {text}")))
}

/// Apply all pending numbered migrations atomically, verify existing checksums,
/// and seed the 13 Revision 2.1 owner budgets + singleton `ledger_state` if empty.
/// A new ledger gets the production kind.
pub fn verify_and_apply_migrations(
    conn: &mut Connection,
    now_wall_s: i64,
) -> Result<i64, StoreError> {
    migrate(conn, now_wall_s, None)
}

/// Same as [`verify_and_apply_migrations`], with the ledger kind that the caller requires.
///
/// Both refusals happen before the first change: a newer schema, and a ledger of another kind.
pub(crate) fn migrate(
    conn: &mut Connection,
    now_wall_s: i64,
    requested_kind: Option<LedgerKind>,
) -> Result<i64, StoreError> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_migrations')",
        [],
        |r| r.get(0),
    )?;

    let mut applied: Vec<(i64, String, String)> = Vec::new();
    if has_table {
        let found: i64 = conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |r| r.get(0),
        )?;
        if found > CURRENT_SCHEMA_VERSION {
            return Err(StoreError::UnsupportedSchemaVersion {
                found,
                max_supported: CURRENT_SCHEMA_VERSION,
            });
        }
        let mut stmt = conn
            .prepare("SELECT version, name, sha256 FROM schema_migrations ORDER BY version ASC")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        for row in rows {
            applied.push(row?);
        }
    }

    if let (Some(requested), Some(found)) = (requested_kind, stored_ledger_kind(conn)?)
        && requested != found
    {
        return Err(StoreError::LedgerKindMismatch { found, requested });
    }

    for mig in MIGRATIONS {
        let expected = sha256_hex(mig.sql);
        if let Some((_, existing_name, existing_sha)) =
            applied.iter().find(|(v, _, _)| *v == mig.version)
        {
            if existing_sha != &expected {
                return Err(StoreError::MigrationChecksumMismatch {
                    version: mig.version,
                    name: existing_name.clone(),
                    expected,
                    actual: existing_sha.clone(),
                });
            }
            continue;
        }

        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute_batch(mig.sql)?;
        if mig.version == 6 {
            audit_quarantine(&tx, now_wall_s)?;
        }
        tx.execute(
            "INSERT INTO schema_migrations(version, name, sha256, applied_wall_s) VALUES (?1, ?2, ?3, ?4)",
            params![mig.version, mig.name, expected, now_wall_s],
        )?;
        tx.commit()?;
    }

    // Seed Revision 2.1 owners + singleton ledger_state idempotently if empty.
    let owner_count: i64 =
        conn.query_row("SELECT COUNT(*) FROM owner_budgets", [], |r| r.get(0))?;
    if owner_count == 0 {
        let plan = verified_rev21_plan();
        plan.verify_conservation()
            .map_err(|e| StoreError::Domain(e.to_string()))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for o in &plan.owners {
            tx.execute(
                "INSERT INTO owner_budgets( 
                    owner_id, colab_limit_mcu, colab_used_mcu, gcp_limit_uusd, gcp_used_uusd, 
                    flow_video_limit, flow_video_used, flow_music_limit, flow_music_used 
                 ) VALUES (?1, ?2, 0, ?3, 0, ?4, 0, ?5, 0)",
                params![
                    o.owner_id,
                    o.colab_mcu.0,
                    o.gcp_uusd.0,
                    o.flow_video.0,
                    o.flow_music.0,
                ],
            )?;
        }
        tx.execute(
            "INSERT INTO ledger_state( 
                id, observed_balance_mcu, balance_observed_wall_s, expiring_tranche_mcu, 
                oldest_tranche_age_days, unsettled_delayed_charges_mcu, reconciliation_pending, 
                last_release_confirmed_wall_s, boot_uuid, last_uptime_ns, last_monotonic_ns, 
                last_wall_s, colab_socket_state, colab_socket_detail, ledger_kind 
             ) VALUES (1, 1000000, ?1, 0, 1, 0, 0, NULL, '', 0, 0, ?1, 'UNKNOWN', 'Not yet probed', ?2)",
            params![
                now_wall_s,
                requested_kind.unwrap_or(LedgerKind::Production).as_str()
            ],
        )?;
        tx.execute(
            "UPDATE accounts SET created_wall_s = ?1 WHERE created_wall_s = 0",
            params![now_wall_s],
        )?;
        tx.execute(
            "UPDATE account_ledger_state SET balance_observed_wall_s = ?1 WHERE balance_observed_wall_s = 0",
            params![now_wall_s],
        )?;
        tx.execute(
            "INSERT INTO audit_events(wall_s, severity, summary) VALUES (?1, 'INFO', 'Initialized cockpit.db (Rev 2.1 strict ledger)')",
            params![now_wall_s],
        )?;
        tx.commit()?;
    }

    let latest: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |r| r.get(0),
    )?;
    Ok(latest)
}

/// Record why the upgrade set `reconciliation_pending`.
fn audit_quarantine(tx: &Transaction<'_>, now_wall_s: i64) -> Result<(), StoreError> {
    let quarantined: i64 = tx.query_row(
        "SELECT COUNT(*) FROM leases WHERE quarantined = 1",
        [],
        |r| r.get(0),
    )?;
    if quarantined > 0 {
        append_audit_event(
            tx,
            now_wall_s.max(0),
            "WARN",
            &format!(
                "Upgrade to schema v6 quarantined {quarantined} legacy lease(s); reconciliation is required"
            ),
        )?;
    }
    Ok(())
}
