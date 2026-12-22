//! Schema v6 upgrade, safety trigger and ledger operation tests.

use std::path::PathBuf;

use rusqlite::{Connection, params};
use ultra_contract::{
    AccountReading, ApprovalKind, ColabAuth, ColabCheck, ColabInventory, ColabIssue, ColabStage,
    GateStatus, ProviderOperationState as Op,
};
use ultra_domain::{
    Accelerator, HardwareCatalogEntry, HardwareSpecKey, LeaseBurnEstimate, LeaseState, MilliCu,
    Seconds, SleepPolicy, WorkloadProfile, checked_reserved_mcu,
};

use super::*;
use crate::{
    CURRENT_SCHEMA_VERSION, LedgerKind, MIGRATIONS, OpenMode, migrations::sha256_hex,
    verify_and_apply_migrations,
};

/// 2026-12-16 UTC.
const T0: i64 = 1_797_400_000;
const OWNER: &str = "TPSExperiments";

fn subject(c: char) -> String {
    c.to_string().repeat(64)
}

fn scalar<T: rusqlite::types::FromSql>(conn: &Connection, sql: &str) -> T {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn refused<T: std::fmt::Debug, E: std::fmt::Display>(result: Result<T, E>, needle: &str) {
    let message = result.expect_err(needle).to_string();
    assert!(
        message.contains(needle),
        "expected {needle:?}, got {message:?}"
    );
}

/// One raw v6 lease row. Release states get a matching release time.
struct Row<'a> {
    id: &'a str,
    profile: &'a str,
    subject: Option<String>,
    accelerator: Accelerator,
    state: &'a str,
    /// The wall-clock and continuous-clock deadlines, which never change after the insert.
    deadline: (Option<i64>, Option<i64>),
}

impl<'a> Row<'a> {
    fn new(id: &'a str, accelerator: Accelerator, state: &'a str) -> Self {
        Self {
            id,
            profile: "per",
            subject: Some(subject('a')),
            accelerator,
            state,
            deadline: (None, None),
        }
    }

    fn reserved_mcu(&self) -> i64 {
        checked_reserved_mcu(
            self.accelerator.surged_rate_mcu_h(),
            Seconds(600),
            Seconds(960),
        )
        .unwrap()
        .0
    }

    fn insert(&self, conn: &Connection) -> rusqlite::Result<usize> {
        let released = matches!(self.state, "RELEASE_CONFIRMED" | "SETTLING" | "RELEASED");
        conn.execute(
            "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state,
                rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s,
                release_confirmed_wall_s, settled_wall_s, job_label, profile_id,
                verified_subject_id, hardware_key, deadline_wall_s, deadline_monotonic_ns)
             VALUES (?1, ?1, ?2, ?3, ?4, ?5, ?6, 600, 960, ?7, ?8, ?9, ?10, 'test', ?11, ?12, ?13,
                ?14, ?15)",
            params![
                self.id,
                OWNER,
                self.accelerator.lane().as_str(),
                self.accelerator.short_name(),
                self.state,
                self.accelerator.surged_rate_mcu_h().0,
                self.reserved_mcu(),
                T0,
                released.then_some(T0 + 10),
                (self.state == "RELEASED").then_some(T0 + 1_300),
                self.profile,
                self.subject,
                HardwareSpecKey::from_accelerator(self.accelerator).canonical_key(),
                self.deadline.0,
                self.deadline.1,
            ],
        )
    }
}

fn simulation() -> LedgerWriter {
    LedgerWriter::open_in_memory(T0).unwrap()
}

/// A simulation ledger with one `RESERVED` L4 lease `l1` and its queued start effect.
fn reserved() -> LedgerWriter {
    reserved_until((None, None))
}

/// [`reserved`] with these deadlines.
fn reserved_until(deadline: (Option<i64>, Option<i64>)) -> LedgerWriter {
    let w = simulation();
    let mut row = Row::new("l1", Accelerator::L4Ada, "RESERVED");
    row.deadline = deadline;
    row.insert(w.raw_connection()).unwrap();
    w.raw_connection()
        .execute(
            "INSERT INTO effect_outbox(idempotency_key, lease_id, effect_kind, payload_json,
                created_wall_s, updated_wall_s) VALUES ('start:l1', 'l1', 'START_RUNTIME', '{}', 1, 1)",
            [],
        )
        .unwrap();
    w
}

fn create_step<'a>(lease_id: &'a str, state: Op) -> ProviderOperationRecord<'a> {
    ProviderOperationRecord {
        lease_id,
        op_kind: ProviderOpKind::Create,
        request_id: "req-1",
        runtime_id: "rt-1",
        operation_name: None,
        state,
        http_status: None,
        wall_s: T0 + 1,
    }
}

fn lease_state(w: &LedgerWriter, id: &str) -> String {
    w.raw_connection()
        .query_row("SELECT state FROM leases WHERE lease_id = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap()
}

// ---------------------------------------------------------------------------
// Migrations
// ---------------------------------------------------------------------------

#[test]
fn released_migrations_keep_their_checksums() {
    let released = [
        "84dc2049f41e194023960df266cb44aedc0a796b4f3b8bc4a957063a39e1ff37",
        "0dda699eade0765f36a61f21a8f7c62ef14b4bac319525bb86357f4de98a5f6c",
        "8fe6507a4fee6f44353b9c014a992d47536cbe8673aa04d3ce5f3ac38f67780a",
        "c2d50130dfa7fb0aca3640fee838e813a289412ead200388c623c21398fd4689",
        "7ed26d3e2927c026b24499a203197d4ad05710bb1da1f3d34499ba3fd369416c",
    ];
    for (migration, expected) in MIGRATIONS.iter().zip(released) {
        assert_eq!(sha256_hex(migration.sql), expected, "{}", migration.name);
    }
    assert_eq!(MIGRATIONS.last().unwrap().version, CURRENT_SCHEMA_VERSION);
}

/// A schema v5 database, as Release 1.2 left it.
fn v5_ledger() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys = ON; PRAGMA recursive_triggers = ON; PRAGMA trusted_schema = OFF;",
    )
    .unwrap();
    for m in &MIGRATIONS[..5] {
        conn.execute_batch(m.sql).unwrap();
        conn.execute(
            "INSERT INTO schema_migrations VALUES (?1, ?2, ?3, 1)",
            params![m.version, m.name, sha256_hex(m.sql)],
        )
        .unwrap();
    }
    conn.execute_batch(
        "INSERT INTO ledger_state(id, observed_balance_mcu, balance_observed_wall_s)
         VALUES (1, 999000, 5);
         INSERT INTO owner_budgets(owner_id, colab_limit_mcu, gcp_limit_uusd, flow_video_limit,
             flow_music_limit) VALUES ('project', 460000, 0, 0, 0);",
    )
    .unwrap();
    conn
}

fn v5_lease(conn: &Connection, id: &str, profile: &str, acc: &str, state: &str, rate: i64) {
    let lane = if acc.starts_with("TPU") { "TPU" } else { "GPU" };
    let released = state == "RELEASED";
    conn.execute(
        "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state,
            rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, release_confirmed_wall_s,
            settled_wall_s, job_label, profile_id)
         VALUES (?1, ?1, 'project', ?2, ?3, ?4, ?5, 600, 960, 9000, 100, ?6, ?7, 'old', ?8)",
        params![
            id,
            lane,
            acc,
            state,
            rate,
            released.then_some(200),
            released.then_some(1_400),
            profile,
        ],
    )
    .unwrap();
}

fn v5_effect(conn: &Connection, key: &str, lease: &str, kind: &str, status: &str, wall_s: i64) {
    conn.execute(
        "INSERT INTO effect_outbox(idempotency_key, lease_id, effect_kind, payload_json, status,
            attempts, created_wall_s, updated_wall_s) VALUES (?1, ?2, ?3, '{}', ?4, 1, ?5, ?5)",
        params![key, lease, kind, status, wall_s],
    )
    .unwrap();
}

#[test]
fn upgrade_v5_keeps_leases_and_effects_and_quarantines_open_leases() {
    let mut conn = v5_ledger();
    v5_lease(&conn, "open-gpu", "per", "G4", "STOP_REQUESTED", 12_880);
    v5_lease(&conn, "open-tpu", "lsc", "TPU v5e-1", "UNKNOWN", 3_554);
    v5_lease(&conn, "old-a100", "per", "A100-80G", "RELEASED", 15_157);
    v5_lease(&conn, "old-l4", "per", "L4", "RELEASED", 2_588);
    v5_lease(&conn, "old-v6e", "lsc", "TPU v6e-1", "RELEASED", 7_004);
    v5_effect(&conn, "s", "old-l4", "START_RUNTIME", "ACKED", 101);
    v5_effect(&conn, "k", "open-tpu", "EMERGENCY_KILL", "PENDING", 150);
    v5_effect(&conn, "r", "open-gpu", "RECONCILE_RUNTIME", "FAILED", 160);

    assert_eq!(
        verify_and_apply_migrations(&mut conn, 500).unwrap(),
        CURRENT_SCHEMA_VERSION
    );

    let violations: i64 = scalar(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check");
    assert_eq!(violations, 0);
    let integrity: String = scalar(&conn, "PRAGMA integrity_check");
    assert_eq!(integrity, "ok");

    type LeaseRow = (String, String, bool, Option<i64>, Option<String>);
    let rows: Vec<LeaseRow> = conn
        .prepare(
            "SELECT lease_id, hardware_key, quarantined, stop_requested_wall_s,
                    verified_subject_id FROM leases ORDER BY lease_id",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let row = |id: &str, key: &str, quarantined: bool, latch: Option<i64>| {
        (
            id.to_string(),
            format!("{key}/SHAPE_STANDARD"),
            quarantined,
            latch,
            None,
        )
    };
    assert_eq!(
        rows,
        [
            row("old-a100", "VARIANT_GPU/A100", false, None),
            row("old-l4", "VARIANT_GPU/L4", false, None),
            row("old-v6e", "VARIANT_TPU/V6E1", false, None),
            // No stop effect: the latch comes from the state.
            row("open-gpu", "VARIANT_GPU/G4", true, Some(100)),
            // A queued stop latches even a lease that already moved to UNKNOWN.
            row("open-tpu", "VARIANT_TPU/V5E1", true, Some(150)),
        ]
    );

    let kinds: (String, String, bool) = conn
        .query_row(
            "SELECT ledger_kind, cap_scope, reconciliation_pending FROM ledger_state",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(kinds, ("production".into(), "GLOBAL".into(), true));
    let held: String = scalar(
        &conn,
        "SELECT group_concat(profile_id) FROM
           (SELECT profile_id FROM account_ledger_state WHERE reconciliation_pending = 1
            ORDER BY profile_id)",
    );
    assert_eq!(held, "lsc,per");
    let audits: i64 = scalar(
        &conn,
        "SELECT COUNT(*) FROM audit_events WHERE summary LIKE '%quarantined 2 legacy%'",
    );
    assert_eq!(audits, 1);

    let effects: String = scalar(
        &conn,
        "SELECT group_concat(outbox_id || idempotency_key || lease_id || status || attempts)
         FROM effect_outbox",
    );
    assert_eq!(
        effects,
        "1sold-l4ACKED1,2kopen-tpuPENDING1,3ropen-gpuFAILED1"
    );
    let indexes: i64 = scalar(
        &conn,
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name IN
           ('idx_outbox_active', 'leases_one_active_per_lane',
            'idx_leases_subject_lane_active', 'leases_one_per_runtime')",
    );
    assert_eq!(indexes, 4);
    conn.execute(
        "INSERT INTO effect_outbox(idempotency_key, lease_id, effect_kind, payload_json,
            created_wall_s, updated_wall_s) VALUES ('n', 'open-gpu', 'STOP_RUNTIME', '{}', 1, 1)",
        [],
    )
    .unwrap();
    let newest: i64 = scalar(&conn, "SELECT MAX(outbox_id) FROM effect_outbox");
    assert_eq!(newest, 4);
    refused(
        conn.execute("DELETE FROM effect_outbox", []),
        "DELETE forbidden",
    );
    refused(conn.execute("DELETE FROM leases", []), "DELETE forbidden");

    // A quarantined lease has no evidence about its create, so it cannot skip settlement.
    conn.execute_batch("UPDATE leases SET state = 'UNKNOWN' WHERE lease_id = 'open-gpu'")
        .unwrap();
    refused(
        conn.execute(
            "UPDATE leases SET state = 'ACTIVE' WHERE lease_id = 'open-gpu'",
            [],
        ),
        "stop latch",
    );

    // A second run changes nothing.
    assert_eq!(
        verify_and_apply_migrations(&mut conn, 600).unwrap(),
        CURRENT_SCHEMA_VERSION
    );
}

#[test]
fn upgrade_of_a_clean_v5_ledger_holds_no_reconciliation() {
    let mut conn = v5_ledger();
    verify_and_apply_migrations(&mut conn, 500).unwrap();
    let pending: i64 = scalar(&conn, "SELECT reconciliation_pending FROM ledger_state");
    assert_eq!(pending, 0);
}

#[test]
fn upgrade_fails_closed_when_two_accounts_hold_the_same_lane() {
    let mut conn = v5_ledger();
    v5_lease(&conn, "per-gpu", "per", "L4", "UNKNOWN", 2_588);
    v5_lease(&conn, "lsc-gpu", "lsc", "L4", "UNKNOWN", 2_588);
    refused(
        verify_and_apply_migrations(&mut conn, 500),
        "UNIQUE constraint failed",
    );
    let version: i64 = scalar(&conn, "SELECT MAX(version) FROM schema_migrations");
    assert_eq!(version, 5);
    let columns: i64 = scalar(
        &conn,
        "SELECT COUNT(*) FROM pragma_table_info('leases') WHERE name = 'quarantined'",
    );
    assert_eq!(columns, 0);
}

#[test]
fn an_upgraded_ledger_over_the_global_cap_can_still_stop_but_not_grow() {
    let mut conn = v5_ledger();
    // 12,880 + 7,004 was legal while each account had its own cap.
    v5_lease(&conn, "per-gpu", "per", "G4", "UNKNOWN", 12_880);
    v5_lease(&conn, "lsc-tpu", "lsc", "TPU v6e-1", "UNKNOWN", 7_004);
    verify_and_apply_migrations(&mut conn, 500).unwrap();
    conn.execute(
        "UPDATE leases SET state = 'STOP_REQUESTED', stop_requested_wall_s = 501",
        [],
    )
    .unwrap();
    refused(
        conn.execute(
            "UPDATE leases SET rate_max_mcu_h = 7005 WHERE lane = 'TPU'",
            [],
        ),
        "immutable",
    );
}

#[test]
fn a_newer_schema_is_refused_without_a_change() {
    let mut conn = v5_ledger();
    verify_and_apply_migrations(&mut conn, 500).unwrap();
    let future = CURRENT_SCHEMA_VERSION + 1;
    conn.execute(
        "INSERT INTO schema_migrations VALUES (?1, 'future_schema', 'unknown', 1)",
        [future],
    )
    .unwrap();
    let before: i64 = scalar(&conn, "PRAGMA schema_version");
    let error = verify_and_apply_migrations(&mut conn, 600).unwrap_err();
    assert!(matches!(
        error,
        StoreError::UnsupportedSchemaVersion {
            found,
            max_supported
        } if found == future && max_supported == CURRENT_SCHEMA_VERSION
    ));
    assert_eq!(scalar::<i64>(&conn, "PRAGMA schema_version"), before);
}

/// A directory inside the workspace `target` folder. Removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-tmp")
            .join(format!("{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_ledger_kind_is_permanent() {
    let dir = Scratch::new("ledger-kind");
    let open = |name: &str, kind| {
        LedgerWriter::open_file_with_kind(dir.0.join(name), OpenMode::CreateOrOpen, kind, T0)
    };
    let mismatch = |result: Result<LedgerWriter, StoreError>, stored: LedgerKind| match result {
        Err(StoreError::LedgerKindMismatch { found, requested }) => {
            assert_eq!(found, stored);
            assert_ne!(requested, stored);
        }
        other => panic!("expected a kind mismatch, got {:?}", other.map(|_| ())),
    };

    let production = LedgerWriter::open_file(dir.0.join("p.db"), OpenMode::CreateOrOpen, T0);
    let production = production.unwrap();
    assert_eq!(production.ledger_kind(), LedgerKind::Production);
    refused(
        production
            .raw_connection()
            .execute("UPDATE ledger_state SET ledger_kind = 'simulation'", []),
        "ledger_kind is permanent",
    );
    drop(production);
    mismatch(open("p.db", LedgerKind::Simulation), LedgerKind::Production);

    drop(open("s.db", LedgerKind::Simulation).unwrap());
    mismatch(
        LedgerWriter::open_file(dir.0.join("s.db"), OpenMode::ExistingOnly, T0),
        LedgerKind::Simulation,
    );
    let again = open("s.db", LedgerKind::Simulation).unwrap();
    assert_eq!(again.ledger_kind(), LedgerKind::Simulation);
    let future = CURRENT_SCHEMA_VERSION + 1;
    again
        .raw_connection()
        .execute(
            "INSERT INTO schema_migrations VALUES (?1, 'future_schema', 'unknown', 1)",
            [future],
        )
        .unwrap();
    drop(again);
    assert!(matches!(
        open("s.db", LedgerKind::Simulation),
        Err(StoreError::UnsupportedSchemaVersion { found, .. }) if found == future
    ));
    assert_eq!(simulation().ledger_kind(), LedgerKind::Simulation);

    // A v5 file is a production ledger. The refusal must not upgrade it.
    let source = v5_ledger();
    let old = dir.0.join("old.db");
    source
        .execute("VACUUM INTO ?1", [old.to_str().unwrap()])
        .unwrap();
    mismatch(
        open("old.db", LedgerKind::Simulation),
        LedgerKind::Production,
    );
    let conn = Connection::open(&old).unwrap();
    let version: i64 = scalar(&conn, "SELECT MAX(version) FROM schema_migrations");
    assert_eq!(version, 5);
}

#[test]
fn production_ledgers_keep_the_simulation_paths_closed() {
    let dir = Scratch::new("production-guards");
    let mut w = LedgerWriter::open_file(dir.0.join("p.db"), OpenMode::CreateOrOpen, T0).unwrap();
    refused(
        w.record_balance_refresh(MilliCu(1), T0, 1),
        "Simulation only",
    );
    refused(
        w.transition_lease("x", LeaseState::Starting, T0, ""),
        "Simulation only",
    );
    refused(w.auto_finalize_settled_leases(T0, 1), "Simulation only");
    refused(w.request_stop("k", None, "", T0), "disabled");
}

#[test]
fn synchronous_stays_full_after_routine_writes() {
    let mut w = simulation();
    w.update_clock_sample("boot", 1, 1, T0).unwrap();
    w.upsert_telemetry_cache("agy_quota", T0, true, "{}", None)
        .unwrap();
    w.upsert_telemetry_batch(&[("colab_api", T0, true, "{}", None)])
        .unwrap();
    w.upsert_account_telemetry("per", "colab_api", T0, true, "{}", None)
        .unwrap();
    w.upsert_active_agy_quota(T0, true, "{}").unwrap();
    let sync: i64 = scalar(w.raw_connection(), "PRAGMA synchronous");
    assert_eq!(sync, 2);
    w.seed_aged_bench_data(T0).unwrap();
}

// ---------------------------------------------------------------------------
// Lease triggers
// ---------------------------------------------------------------------------

#[test]
fn one_lane_and_one_rate_cap_cover_both_accounts() {
    let w = simulation();
    let conn = w.raw_connection();
    Row::new("per-gpu", Accelerator::G4Blackwell, "RESERVED")
        .insert(conn)
        .unwrap();

    // A second account and subject gets no second GPU lane.
    let mut other = Row::new("lsc-gpu", Accelerator::L4Ada, "RESERVED");
    other.profile = "lsc";
    other.subject = Some(subject('b'));
    refused(other.insert(conn), "UNIQUE constraint failed");

    // 12,880 + 7,004 exceeds the cap, whatever the account or subject.
    let mut tpu = Row::new("lsc-tpu", Accelerator::TpuV6e1, "RESERVED");
    tpu.profile = "lsc";
    tpu.subject = Some(subject('b'));
    refused(tpu.insert(conn), "combined surged rate");

    // A lease without a subject cannot bypass the cap either.
    conn.execute_batch("SAVEPOINT quarantine").unwrap();
    refused(
        conn.execute(
            "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state,
                rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label,
                hardware_key, quarantined)
             VALUES ('q', 'q', 'TPSExperiments', 'TPU', 'TPU v6e-1', 'UNKNOWN', 7004, 600, 960,
                9000, 1, 'q', 'VARIANT_TPU/V6E1/SHAPE_STANDARD', 1)",
            [],
        ),
        "combined surged rate",
    );
    conn.execute_batch("ROLLBACK TO quarantine; RELEASE quarantine")
        .unwrap();

    // Terminal rows hold neither the lane nor the rate.
    conn.execute(
        "UPDATE leases SET state = 'VOIDED' WHERE lease_id = 'per-gpu'",
        [],
    )
    .unwrap();
    tpu.insert(conn).unwrap();
    other.insert(conn).unwrap();
    let cpu = conn.execute(
        "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state,
            rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label,
            verified_subject_id, hardware_key)
         VALUES ('c', 'c', 'TPSExperiments', 'CPU', 'L4', 'RELEASED', 1, 600, 960, 9, 1, 'c',
            printf('%064d', 0), 'VARIANT_CPU/NONE/SHAPE_STANDARD')",
        [],
    );
    refused(cpu, "CHECK constraint failed");
}

#[test]
fn an_open_lease_needs_a_subject_unless_it_is_quarantined() {
    let w = simulation();
    let conn = w.raw_connection();
    let mut row = Row::new("l1", Accelerator::L4Ada, "RESERVED");
    row.subject = None;
    refused(row.insert(conn), "CHECK constraint failed");
    row.subject = Some("short".into());
    refused(row.insert(conn), "CHECK constraint failed");

    // The subject of a stored lease never changes.
    row.subject = Some(subject('a'));
    row.insert(conn).unwrap();
    refused(
        conn.execute("UPDATE leases SET verified_subject_id = NULL", []),
        "immutable",
    );

    // Only a quarantined row can have no subject, and it cannot leave quarantine.
    let w = simulation();
    let conn = w.raw_connection();
    insert_quarantined_without_subject(conn, "q1");
    refused(
        conn.execute("UPDATE leases SET quarantined = 0", []),
        "immutable",
    );
}

/// An open legacy row: quarantined, and without a verified subject.
fn insert_quarantined_without_subject(conn: &Connection, id: &str) {
    conn.execute(
        "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state,
            rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label,
            hardware_key, quarantined)
         VALUES (?1, ?1, ?2, 'GPU', 'L4', 'UNKNOWN', 2977, 600, 960, 1291, 1, 'legacy',
            'VARIANT_GPU/L4/SHAPE_STANDARD', 1)",
        params![id, OWNER],
    )
    .unwrap();
}

#[test]
fn a_create_that_can_exist_is_never_voided() {
    let paths: [&[Op]; 5] = [
        &[Op::Sent],
        &[Op::Sent, Op::Ambiguous],
        &[Op::Sent, Op::Accepted],
        &[Op::Sent, Op::Succeeded],
        &[Op::Sent, Op::Failed],
    ];
    for path in paths {
        let mut w = reserved();
        w.record_provider_operation(&create_step("l1", Op::Intent))
            .unwrap();
        for &step in path {
            w.record_provider_operation(&create_step("l1", step))
                .unwrap();
        }
        refused(
            w.transition_lease("l1", LeaseState::Voided, T0 + 2, "void"),
            "illegal lease transition",
        );
        refused(
            w.raw_connection()
                .execute("UPDATE leases SET state = 'VOIDED'", []),
            "anti-void",
        );
        // Neither history rewrite opens the bypass.
        refused(
            w.raw_connection()
                .execute("UPDATE provider_operations SET state = 'INTENT'", []),
            "illegal provider operation transition",
        );
        if path.len() > 1 {
            // From `SUCCEEDED` there is no way to `FAILED`, so the transition guard fires first.
            let guard = if path.last() == Some(&Op::Succeeded) {
                "illegal provider operation transition"
            } else {
                "a definite refusal must answer the create request directly"
            };
            refused(
                w.raw_connection().execute(
                    "UPDATE provider_operations
                     SET state = 'FAILED', definite_non_creating_refusal = 1",
                    [],
                ),
                guard,
            );
            refused(
                w.mark_operation_definite_refusal_and_void_lease("req-1", 403, T0 + 3),
                "cannot be a definite refusal",
            );
        }
        assert_eq!(lease_state(&w, "l1"), "RESERVED");
    }
}

#[test]
fn an_unsent_or_definitely_refused_create_is_voided() {
    // No operation, and intent only.
    for intent in [false, true] {
        let mut w = reserved();
        if intent {
            w.record_provider_operation(&create_step("l1", Op::Intent))
                .unwrap();
        }
        w.transition_lease("l1", LeaseState::Voided, T0 + 2, "never sent")
            .unwrap();
        assert_eq!(lease_state(&w, "l1"), "VOIDED");
        assert!(w.pending_outbox_items(10).unwrap().is_empty());
        refused(
            w.raw_connection()
                .execute("UPDATE leases SET state = 'RESERVED'", []),
            "terminal lease state",
        );
    }

    let mut w = reserved();
    w.record_provider_operation(&create_step("l1", Op::Intent))
        .unwrap();
    w.record_provider_operation(&create_step("l1", Op::Sent))
        .unwrap();
    // These answers do not prove that nothing was created.
    for status in [200, 408, 409, 500, 503] {
        refused(
            w.mark_operation_definite_refusal_and_void_lease("req-1", status, T0 + 3),
            "does not prove",
        );
    }
    for _ in 0..2 {
        assert_eq!(
            w.mark_operation_definite_refusal_and_void_lease("req-1", 403, T0 + 3)
                .unwrap(),
            "l1"
        );
    }
    assert_eq!(lease_state(&w, "l1"), "VOIDED");
    assert!(w.pending_outbox_items(10).unwrap().is_empty());
}

#[test]
fn a_refusal_rolls_back_when_the_lease_cannot_be_voided() {
    let mut w = reserved();
    w.record_provider_operation(&create_step("l1", Op::Intent))
        .unwrap();
    w.record_provider_operation(&create_step("l1", Op::Sent))
        .unwrap();
    w.request_stop("stop", Some("l1"), "operator", T0 + 2)
        .unwrap();
    refused(
        w.mark_operation_definite_refusal_and_void_lease("req-1", 403, T0 + 3),
        "cannot be voided",
    );
    let state: String = scalar(w.raw_connection(), "SELECT state FROM provider_operations");
    assert_eq!(state, "SENT");
}

#[test]
fn a_stop_request_is_permanent() {
    let mut w = reserved();
    w.record_provider_operation(&create_step("l1", Op::Intent))
        .unwrap();
    w.request_stop("stop", Some("l1"), "operator", T0 + 5)
        .unwrap();
    let latch: i64 = scalar(
        w.raw_connection(),
        "SELECT stop_requested_wall_s FROM leases",
    );
    assert_eq!(latch, T0 + 5);
    // The unsent create cannot leave the Mac after the stop.
    refused(
        w.record_provider_operation(&create_step("l1", Op::Sent)),
        "stop latched",
    );

    w.transition_lease("l1", LeaseState::Unknown, T0 + 6, "sleep")
        .unwrap();
    refused(
        w.transition_lease("l1", LeaseState::Active, T0 + 7, "resume"),
        "stop latched",
    );
    for sql in [
        "UPDATE leases SET state = 'ACTIVE'",
        "UPDATE leases SET state = 'STARTING'",
        "UPDATE leases SET stop_requested_wall_s = NULL",
        "UPDATE leases SET stop_requested_wall_s = NULL, state = 'ACTIVE'",
    ] {
        refused(w.raw_connection().execute(sql, []), "stop latch");
    }
    // A later stop keeps the first time.
    w.request_stop("stop-again", Some("l1"), "operator", T0 + 9)
        .unwrap();
    let latch: i64 = scalar(
        w.raw_connection(),
        "SELECT stop_requested_wall_s FROM leases",
    );
    assert_eq!(latch, T0 + 5);
}

#[test]
fn provider_operations_need_an_intent_and_one_create_per_lease() {
    let mut w = reserved();
    refused(
        w.record_provider_operation(&create_step("l1", Op::Sent)),
        "intent",
    );
    let first = w
        .record_provider_operation(&create_step("l1", Op::Intent))
        .unwrap();
    assert_eq!(
        w.record_provider_operation(&create_step("l1", Op::Intent))
            .unwrap(),
        first
    );
    let mut second = create_step("l1", Op::Intent);
    second.request_id = "req-2";
    second.runtime_id = "rt-2";
    refused(w.record_provider_operation(&second), "already has a create");
    let mut moved = create_step("l1", Op::Sent);
    moved.runtime_id = "rt-other";
    refused(w.record_provider_operation(&moved), "another operation");
    let mut delete = create_step("l1", Op::Intent);
    delete.op_kind = ProviderOpKind::Delete;
    delete.request_id = "del-1";
    w.record_provider_operation(&delete).unwrap();
    refused(
        w.raw_connection()
            .execute("DELETE FROM provider_operations", []),
        "DELETE forbidden",
    );
}

// ---------------------------------------------------------------------------
// Verified Colab reading
// ---------------------------------------------------------------------------

fn check(wall_s: i64, who: Option<char>, balance_mcu: Option<i64>) -> ColabCheck {
    ColabCheck {
        checked_wall_s: wall_s,
        auth: ColabAuth::Oauth,
        account_id: who.map(subject),
        stage: ColabStage::Usage,
        issue: balance_mcu.is_none().then_some(ColabIssue::Network),
        reading: balance_mcu.map(|mcu| AccountReading {
            observed_wall_s: wall_s,
            balance_mcu: MilliCu(mcu),
            rate_mcu_h: MilliCu(5),
            active_assignments: 0,
        }),
        inventory: ColabInventory::default(),
    }
}

#[test]
fn only_the_latest_check_counts() {
    let mut w = simulation();
    let alice = subject('a');
    let read = |w: &LedgerWriter, now| {
        w.latest_verified_colab_reading("per", &alice, now, 60)
            .unwrap()
    };
    // The seeded ledger balance is never a reading.
    assert_eq!(read(&w, T0), None);

    w.record_colab_check(&check(T0, Some('a'), Some(1_400_000)))
        .unwrap();
    let reading = read(&w, T0 + 60).unwrap();
    assert_eq!(reading.balance_mcu, MilliCu(1_400_000));
    assert_eq!(reading.rate_mcu_h, MilliCu(5));
    assert_eq!(reading.runtimes_listed_count(), None);
    assert_eq!(read(&w, T0 + 61), None, "too old");
    assert_eq!(read(&w, T0 - 1), None, "from the future");
    assert_eq!(
        w.latest_verified_colab_reading("per", &subject('b'), T0, 60)
            .unwrap(),
        None
    );
    assert_eq!(
        w.latest_verified_colab_reading("lsc", &alice, T0, 60)
            .unwrap(),
        None
    );

    // A newer failure hides the older success.
    w.record_colab_check(&check(T0 + 1, Some('a'), None))
        .unwrap();
    assert_eq!(read(&w, T0 + 2), None);
    w.record_colab_check(&check(T0 + 3, Some('b'), Some(9)))
        .unwrap();
    assert_eq!(read(&w, T0 + 4), None);
    w.record_colab_check(&check(T0 + 5, None, None)).unwrap();

    assert_eq!(
        w.colab_check_reliability("per", &alice, T0 + 5, 100)
            .unwrap(),
        CheckReliability {
            checks: 3,
            successes: 1
        }
    );
}

// ---------------------------------------------------------------------------
// Monthly settlement and ceilings
// ---------------------------------------------------------------------------

fn window(key: &str, who: char, estimates: &[(&str, i64)], delta: i64) -> SettlementWindow {
    SettlementWindow {
        idempotency_key: key.into(),
        verified_subject_id: subject(who),
        leases: estimates
            .iter()
            .map(|&(id, mcu)| LeaseBurnEstimate {
                lease_id: id.into(),
                estimated_burn: MilliCu(mcu),
            })
            .collect(),
        observed_delta_mcu: delta,
        total_active_duration_s: 600,
        wall_s: T0 + 2_000,
    }
}

fn owner_left(w: &LedgerWriter) -> i64 {
    w.owner_remaining_mcu_for_period(OWNER, "2026-12")
        .unwrap()
        .0
}

fn subject_left(w: &LedgerWriter, who: char) -> i64 {
    w.subject_early_remaining_mcu_for_period(&subject(who), "2026-12")
        .unwrap()
        .0
}

#[test]
fn budget_periods_follow_the_utc_calendar() {
    for (wall_s, period) in [
        (0, "1970-01"),
        (-1, "1969-12"),
        (T0, "2026-12"),
        (1_798_761_599, "2026-12"),
        (1_798_761_600, "2027-01"),
        (1_835_481_599, "2028-02"),
        (1_835_481_600, "2028-03"),
    ] {
        assert_eq!(budget_period_utc(wall_s), period, "{wall_s}");
    }
    let w = simulation();
    for bad in ["2026-13", "2026-00", "2026-1", "202612", "", "2026-é"] {
        refused(w.owner_remaining_mcu_for_period(OWNER, bad), "YYYY-MM");
    }
}

#[test]
fn three_settlement_branches_book_a_pooled_owner_budget() {
    let mut w = simulation();
    let conn = w.raw_connection();
    let limit: i64 = scalar(
        conn,
        "SELECT colab_limit_mcu FROM owner_budgets WHERE owner_id = 'TPSExperiments'",
    );
    assert_eq!(limit, 460_000);
    let owners: i64 = scalar(conn, "SELECT COUNT(*) FROM owner_budgets");
    assert_eq!(owners, 14);
    for id in ["a1", "a2", "a3", "a4"] {
        Row::new(id, Accelerator::L4Ada, "RELEASED")
            .insert(conn)
            .unwrap();
    }
    let mut other = Row::new("b1", Accelerator::L4Ada, "SETTLING");
    other.profile = "lsc";
    other.subject = Some(subject('b'));
    other.insert(conn).unwrap();
    let b_reserved = other.reserved_mcu();
    assert_eq!(owner_left(&w), 460_000 - b_reserved);

    // Branch 1: the balance change splits over the estimates.
    let pro_rata = window("w1", 'a', &[("a1", 300), ("a2", 100)], 200);
    let outcome = w.settle_monthly_window(&pro_rata).unwrap();
    assert_eq!(outcome.branch, ResolutionBranch::ProRata);
    assert_eq!(outcome.attribution.leases[0].settled_mcu, MilliCu(150));
    assert_eq!(outcome.attribution.leases[1].settled_mcu, MilliCu(50));
    // A retry books nothing again, and another command cannot take the key.
    let mut retry = pro_rata.clone();
    retry.wall_s += 5;
    assert_eq!(w.settle_monthly_window(&retry).unwrap(), outcome);
    refused(
        w.settle_monthly_window(&window("w1", 'a', &[("a1", 300)], 200)),
        "idempotency key conflict",
    );
    refused(
        w.settle_monthly_window(&window("again", 'a', &[("a1", 300)], 1)),
        "already settled",
    );

    // Branch 2: use above the estimates is unattributed, and no project pays it.
    let excess = w
        .settle_monthly_window(&window("w2", 'a', &[("a3", 100)], 700))
        .unwrap();
    assert_eq!(excess.branch, ResolutionBranch::EstimatedPlusUnattributed);
    assert_eq!(excess.attribution.unattributed_mcu, MilliCu(600));

    // Branch 3: a lagging balance holds the estimate. It still counts for both ceilings.
    let held = w
        .settle_monthly_window(&window("w3", 'a', &[("a4", 80)], 0))
        .unwrap();
    assert_eq!(held.branch, ResolutionBranch::UnresolvedHold);
    w.settle_monthly_window(&window("w4", 'b', &[("b1", 40)], 40))
        .unwrap();

    // Owner: 200 + 100 settled and 80 held for subject a, 40 settled for subject b. The open
    // `SETTLING` lease still holds the unbooked part of its reservation.
    assert_eq!(owner_left(&w), 460_000 - 420 - (b_reserved - 40));
    assert_eq!(subject_left(&w, 'a'), 920_000 - 380 - 600);
    assert_eq!(subject_left(&w, 'b'), 920_000 - b_reserved);
    let used: i64 = scalar(
        w.raw_connection(),
        "SELECT colab_used_mcu FROM owner_budgets WHERE owner_id = 'TPSExperiments'",
    );
    assert_eq!(used, 340, "a held estimate is not settled use");

    // The balance arrives. The hold becomes settled use once, and cannot shrink on the way.
    refused(
        w.settle_monthly_window(&window("w5-small", 'a', &[("a4", 1)], 1)),
        "held estimate cannot change",
    );
    w.settle_monthly_window(&window("w5", 'a', &[("a4", 80)], 80))
        .unwrap();
    assert_eq!(subject_left(&w, 'a'), 920_000 - 380 - 600);
    let usage: (i64, i64) = w
        .raw_connection()
        .query_row(
            "SELECT settled_mcu, unresolved_mcu FROM owner_monthly_usage
             WHERE budget_period = '2026-12' AND owner_id = 'TPSExperiments'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(usage, (420, 0));
    refused(
        w.raw_connection()
            .execute("UPDATE settlements SET settled_mcu = 0", []),
        "immutable",
    );
    for table in [
        "settlements",
        "owner_monthly_usage",
        "subject_monthly_unattributed",
    ] {
        refused(
            w.raw_connection()
                .execute(&format!("DELETE FROM {table}"), []),
            "DELETE forbidden",
        );
    }
}

#[test]
fn a_rejected_window_books_nothing() {
    let mut w = simulation();
    Row::new("done", Accelerator::L4Ada, "RELEASED")
        .insert(w.raw_connection())
        .unwrap();
    Row::new("running", Accelerator::TpuV5e1, "ACTIVE")
        .insert(w.raw_connection())
        .unwrap();
    for (bad, needle) in [
        (window("n", 'a', &[("done", 10)], -1), "deposit or refund"),
        (
            window("r", 'a', &[("done", 10), ("running", 10)], 5),
            "did not confirm",
        ),
        (window("s", 'b', &[("done", 10)], 5), "does not belong"),
        (window("m", 'a', &[("missing", 10)], 5), "lease not found"),
        (
            window("d", 'a', &[("done", 10), ("done", 10)], 5),
            "listed twice",
        ),
    ] {
        refused(w.settle_monthly_window(&bad), needle);
    }
    let booked: i64 = scalar(w.raw_connection(), "SELECT COUNT(*) FROM settlements");
    assert_eq!(booked, 0);
    let usage: i64 = scalar(
        w.raw_connection(),
        "SELECT COUNT(*) FROM owner_monthly_usage",
    );
    assert_eq!(usage, 0);
}

#[test]
fn the_early_ceiling_of_a_subject_is_920_cu() {
    let mut w = simulation();
    assert_eq!(subject_left(&w, 'a'), 920_000);
    w.settle_monthly_window(&window("big", 'a', &[], 919_000))
        .unwrap();
    assert_eq!(subject_left(&w, 'a'), 1_000);
    assert_eq!(subject_left(&w, 'b'), 920_000);
    // An open reservation counts, and the remainder never goes below zero.
    Row::new("open", Accelerator::L4Ada, "ACTIVE")
        .insert(w.raw_connection())
        .unwrap();
    assert_eq!(subject_left(&w, 'a'), 0);
    // A lease without a subject counts against every subject.
    let w = simulation();
    assert_eq!(subject_left(&w, 'b'), 920_000);
    insert_quarantined_without_subject(w.raw_connection(), "legacy");
    assert_eq!(subject_left(&w, 'b'), 920_000 - 1_291);
}

// ---------------------------------------------------------------------------
// Catalogue, approvals and gate evidence
// ---------------------------------------------------------------------------

#[test]
fn the_catalogue_stores_only_consistent_entries() {
    let mut w = simulation();
    let key = HardwareSpecKey::from_accelerator(Accelerator::L4Ada);
    let mut entry = HardwareCatalogEntry::new(key, true, Some((MilliCu(2_977), T0)), Some(23_034));
    w.upsert_hardware_catalog(&entry, T0).unwrap();
    entry.eligible = false;
    refused(w.upsert_hardware_catalog(&entry, T0 + 1), "not eligible");
    entry.allocatable = false;
    w.upsert_hardware_catalog(&entry, T0 + 1).unwrap();
    let row: (bool, bool, i64) = w
        .raw_connection()
        .query_row(
            "SELECT eligible, allocatable, updated_wall_s FROM hardware_catalog",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(row, (false, false, T0 + 1));
    refused(
        w.raw_connection()
            .execute("UPDATE hardware_catalog SET allocatable = 1", []),
        "CHECK constraint failed",
    );
}

fn approval(id: &str) -> NewApproval {
    NewApproval {
        approval_id: id.into(),
        kind: ApprovalKind::Runtime,
        profile_id: "per".into(),
        verified_subject_id: subject('a'),
        owner_id: OWNER.into(),
        hardware_key: "VARIANT_GPU/L4/SHAPE_STANDARD".into(),
        workload: WorkloadProfile::InteractiveCompute,
        sleep_policy: SleepPolicy::StopOnSleep,
        diagnostic_sha256: None,
        max_ttl_s: Seconds(600),
        max_reservation_mcu: MilliCu(10_000),
        created_wall_s: T0,
        expires_wall_s: T0 + 100,
        human_auth_nonce: format!("nonce-{id}"),
        canonical_request_sha256: subject('c'),
    }
}

#[test]
fn an_approval_binds_one_matching_lease_one_time() {
    let mut w = reserved();
    let mut short = approval("short-ttl");
    short.max_ttl_s = Seconds(599);
    let mut other = approval("other-subject");
    other.verified_subject_id = subject('b');
    for bad in [&short, &other] {
        w.issue_approval(bad).unwrap();
    }
    refused(w.consume_approval("short-ttl", "l1", T0), "max_ttl_s");
    refused(
        w.consume_approval("other-subject", "l1", T0),
        "verified_subject_id",
    );
    let mut calibration = approval("cal");
    calibration.kind = ApprovalKind::Calibration;
    calibration.workload = WorkloadProfile::Calibration;
    refused(w.issue_approval(&calibration), "diagnostic hash");

    w.issue_approval(&approval("ok")).unwrap();
    refused(w.consume_approval("ok", "l1", T0 + 100), "expired");
    w.consume_approval("ok", "l1", T0 + 99).unwrap();
    w.consume_approval("ok", "l1", T0 + 99).unwrap();
    refused(w.consume_approval("ok", "l2", T0 + 99), "already consumed");
    let bound: String = scalar(w.raw_connection(), "SELECT approval_id FROM leases");
    assert_eq!(bound, "ok");
    for sql in [
        "UPDATE approvals SET max_ttl_s = 9999 WHERE approval_id = 'short-ttl'",
        "UPDATE approvals SET consumed_by_lease_id = NULL WHERE approval_id = 'ok'",
    ] {
        refused(w.raw_connection().execute(sql, []), "approval");
    }
}

const L4: &str = "VARIANT_GPU/L4/SHAPE_STANDARD";

fn evidence<'a>(gate_id: &'a str, who: &'a str) -> GateEvidenceRecord<'a> {
    GateEvidenceRecord {
        profile_id: "per",
        gate_id,
        status: GateStatus::Pass,
        tail_s_unlocked: None,
        evidence_summary: "summary",
        detail: "detail",
        verified_wall_s: T0,
        verified_subject_id: who,
        hardware_key: Some(L4),
        image_version: Some("image-7"),
        policy_rev: 2,
        expires_wall_s: Some(T0 + 60),
        evidence_hash: "hash",
        source: TrustedGateSource::DaemonInternal,
    }
}

#[test]
fn gate_evidence_counts_only_in_its_own_partition() {
    let mut w = simulation();
    let alice = subject('a');
    let current = |w: &LedgerWriter, gate: &str, who: &str, hw, image, rev, now| {
        w.is_gate_current_v6("per", gate, who, hw, image, rev, now)
            .unwrap()
    };
    let gates = [
        "G1", "G2", "G3", "G4", "G5", "G6", "G7", "G8", "G9", "G10", "G11", "G12",
    ];
    for gate in gates {
        // A legacy row without a source never counts.
        w.record_account_gate("per", gate, GateStatus::Pass, None, "old", "old", T0)
            .unwrap();
        assert!(!current(&w, gate, &alice, Some(L4), Some("image-7"), 2, T0));
        w.record_gate_evidence_v6(&evidence(gate, &alice)).unwrap();
        assert!(current(&w, gate, &alice, Some(L4), Some("image-7"), 2, T0));
        assert!(!current(
            &w,
            gate,
            &subject('b'),
            Some(L4),
            Some("image-7"),
            2,
            T0
        ));
        assert!(!current(&w, gate, &alice, Some(L4), Some("image-7"), 3, T0));
        assert!(!current(
            &w,
            gate,
            &alice,
            Some(L4),
            Some("image-7"),
            2,
            T0 + 60
        ));
    }
    let tpu = Some("VARIANT_TPU/V5E1/SHAPE_STANDARD");
    for gate in ["G1", "G11"] {
        assert!(!current(&w, gate, &alice, tpu, None, 2, T0));
        assert!(!current(&w, gate, &alice, None, Some("image-7"), 2, T0));
    }
    assert!(!current(&w, "G4", &alice, Some(L4), Some("image-8"), 2, T0));
    assert!(!current(&w, "G4", &alice, Some(L4), None, 2, T0));
    for unknown in ["", "G0", "G13", "g11"] {
        assert!(!current(
            &w,
            unknown,
            &alice,
            Some(L4),
            Some("image-7"),
            2,
            T0
        ));
    }

    // A later failure in the same partition wins. An untrusted row cannot restore the pass.
    let mut fail = evidence("G11", &alice);
    fail.status = GateStatus::Fail;
    w.record_gate_evidence_v6(&fail).unwrap();
    w.record_account_gate("per", "G11", GateStatus::Pass, None, "old", "old", T0)
        .unwrap();
    assert!(!current(&w, "G11", &alice, Some(L4), None, 2, T0));
    // A failure on other hardware does not revoke this partition.
    let mut elsewhere = evidence("G1", &alice);
    elsewhere.status = GateStatus::Fail;
    elsewhere.hardware_key = tpu;
    w.record_gate_evidence_v6(&elsewhere).unwrap();
    assert!(current(&w, "G1", &alice, Some(L4), None, 2, T0));

    let mut unbound = evidence("G4", &alice);
    unbound.image_version = None;
    refused(w.record_gate_evidence_v6(&unbound), "partition key");
    refused(
        w.raw_connection().execute(
            "INSERT INTO account_gate_audit_seq(profile_id, gate_id, status, evidence_summary,
                detail, verified_wall_s, source) VALUES ('per','G1','PASS','x','x',1,'OPERATOR')",
            [],
        ),
        "invalid gate evidence source",
    );
}

#[test]
fn bundled_sqlite_meets_wal_reset_fix_floor() {
    let w = simulation();
    assert!(rusqlite::version_number() >= 3_051_003);
    let ver = w.sqlite_version().unwrap();
    assert!(
        ver.starts_with("3.55."),
        "expected bundled SQLite 3.55.x, got {ver}"
    );
}

#[test]
fn dynamic_catalog_hardware_can_hold_leases_and_rejects_malformed_key() {
    let w = simulation();
    let conn = w.raw_connection();
    let who = subject('h');
    conn.execute(
        "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state,
            rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label, profile_id,
            verified_subject_id, hardware_key)
         VALUES ('h100-1', 'h100-1', ?1, 'GPU', 'H100', 'RESERVED', 15000, 600, 960,
            6500, ?2, 'dynamic', 'per', ?3, 'VARIANT_GPU/H100/SHAPE_STANDARD')",
        params![OWNER, T0, who],
    )
    .unwrap();

    refused(
        conn.execute(
            "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state,
                rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label, profile_id,
                verified_subject_id, hardware_key)
             VALUES ('bad-key', 'bad-key', ?1, 'GPU', 'H100', 'RESERVED', 1000, 600, 960,
                500, ?2, 'bad', 'per', ?3, 'H100')",
            params![OWNER, T0, who],
        ),
        "CHECK constraint failed",
    );

    refused(
        conn.execute(
            "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state,
                rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label, profile_id,
                verified_subject_id, hardware_key)
             VALUES ('empty-acc', 'empty-acc', ?1, 'GPU', '', 'RESERVED', 1000, 600, 960,
                500, ?2, 'bad', 'per', ?3, 'VARIANT_GPU/H100/SHAPE_STANDARD')",
            params![OWNER, T0, who],
        ),
        "CHECK constraint failed",
    );
}

// ---------------------------------------------------------------------------
// Orchestration: the guards that hold also when a worker asks for the wrong step
// ---------------------------------------------------------------------------

/// `reserved()` with a sent create, as the orchestrator leaves it before the POST.
fn sent() -> LedgerWriter {
    let mut w = reserved();
    w.record_provider_operation(&create_step("l1", Op::Intent))
        .unwrap();
    w.begin_create_send("l1", T0 + 2, 0).unwrap();
    w
}

fn stop_l1(w: &mut LedgerWriter) -> i64 {
    let ids = ["l1".to_string()];
    let record = w
        .record_stop_selected("stop-key", &ids, "test", T0 + 3)
        .unwrap();
    assert!(record.voided.is_empty());
    record.outbox_ids[0]
}

#[test]
fn a_release_is_refused_while_a_late_create_can_land() {
    let mut w = sent();
    let stop = stop_l1(&mut w);
    let release = |w: &mut LedgerWriter, at| {
        w.ack_stop_outbox_and_confirm_release(stop, ReleaseEvidence::VerifiedAbsent, at)
    };
    refused(release(&mut w, T0 + 4), "late create");
    w.record_create_resolution(
        "l1",
        &CreateResolution::Ambiguous { http_status: None },
        T0 + 4,
    )
    .unwrap();
    refused(release(&mut w, T0 + 1_000), "late create");
    assert_eq!(lease_state(&w, "l1"), "STOP_REQUESTED");

    // Only a person can end it, after the quiet period and two later absences.
    let quiet_end = T0 + 4 + OPERATOR_QUIET_PERIOD_S;
    refused(
        w.confirm_ambiguous_absent("l1", "n", quiet_end),
        "not ready",
    );
    w.record_runtime_absent_check("l1", quiet_end - 100)
        .unwrap();
    w.record_runtime_absent_check("l1", quiet_end - 50).unwrap();
    refused(
        w.confirm_ambiguous_absent("l1", "n", quiet_end),
        "not ready",
    );
    w.record_runtime_absent_check("l1", quiet_end).unwrap();
    w.confirm_ambiguous_absent("l1", "n", quiet_end).unwrap();
    assert_eq!(lease_state(&w, "l1"), "SETTLING");
    let conn = w.raw_connection();
    let definite: i64 = scalar(
        conn,
        "SELECT definite_non_creating_refusal FROM provider_operations",
    );
    assert_eq!(definite, 0);
    let open: i64 = scalar(
        conn,
        "SELECT COUNT(*) FROM effect_outbox WHERE status <> 'ACKED'",
    );
    assert_eq!(open, 0);
}

#[test]
fn a_refusal_under_a_stop_leaves_the_release_to_the_stop_path() {
    let mut w = sent();
    let stop = stop_l1(&mut w);
    assert!(!w.record_create_refusal("l1", Some(403), T0 + 4).unwrap());
    assert_eq!(lease_state(&w, "l1"), "STOP_REQUESTED");
    w.ack_stop_outbox_and_confirm_release(stop, ReleaseEvidence::VerifiedAbsent, T0 + 5)
        .unwrap();
    assert_eq!(lease_state(&w, "l1"), "SETTLING");

    for status in [408, 409, 500] {
        let mut w = sent();
        refused(
            w.record_create_refusal("l1", Some(status), T0 + 4),
            "does not prove",
        );
    }
}

#[test]
fn a_stop_names_an_exact_set_and_repeats_to_the_same_result() {
    let mut w = sent();
    let wrong = ["l1".to_string(), "l2".to_string()];
    refused(
        w.record_stop_all_confirmed("k", &wrong, "r", T0),
        "targets changed",
    );
    refused(
        w.record_stop_selected("k", &[], "r", T0),
        "needs a key and a lease",
    );
    let ids = ["l1".to_string()];
    let first = w.record_stop_all_confirmed("k", &ids, "r", T0).unwrap();
    let again = w.record_stop_all_confirmed("k", &ids, "r", T0 + 9).unwrap();
    assert_eq!(first, again);
    let commands: i64 = scalar(
        w.raw_connection(),
        "SELECT COUNT(*) FROM effect_outbox WHERE effect_kind = 'UNASSIGN_RUNTIME'",
    );
    assert_eq!(commands, 1);

    let effect = w.pending_stop_effects().unwrap().remove(0);
    for _ in 0..2 {
        w.begin_stop_attempt(effect.outbox_id, T0).unwrap();
        w.finish_stop_attempt(effect.outbox_id, true, T0).unwrap();
    }
    let failed = w.pending_stop_effects().unwrap().remove(0);
    assert_eq!((failed.attempts, failed.consecutive_failures), (2, 2));
    w.finish_stop_attempt(effect.outbox_id, false, T0).unwrap();
    assert_eq!(w.pending_stop_effects().unwrap()[0].consecutive_failures, 0);
}

#[test]
fn hardware_that_v3_cannot_name_still_counts_in_every_total() {
    let w = simulation();
    let conn = w.raw_connection();
    conn.execute(
        "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state,
            rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label, profile_id,
            verified_subject_id, hardware_key)
         VALUES ('h100-1', 'h100-1', ?1, 'GPU', 'VARIANT_GPU/H100/SHAPE_STANDARD', 'ACTIVE',
            15000, 600, 960, 6500, ?2, 'dynamic', 'per', ?3, 'VARIANT_GPU/H100/SHAPE_STANDARD')",
        params![OWNER, T0, subject('h')],
    )
    .unwrap();
    let doctor = ultra_contract::DoctorReport {
        checked_wall_s: T0,
        all_passed: true,
        mac_loopback_ok: true,
        checks: Vec::new(),
    };
    let snap = crate::snapshot::read_snapshot_from_conn(
        conn,
        1,
        T0,
        true,
        doctor,
        std::time::Instant::now(),
    )
    .unwrap();
    assert!(snap.active_leases.is_empty());
    assert_eq!(snap.runtime_leases.len(), 1);
    assert_eq!(snap.combined_rate_mcu_h, MilliCu(15_000));
    let owner = snap.owners.iter().find(|o| o.owner_id == OWNER).unwrap();
    assert_eq!(owner.colab_reserved_mcu, MilliCu(6_500));
    let account = &snap.accounts[0];
    assert_eq!(account.active_lease_count, 1);
    assert_eq!(account.combined_rate_mcu_h, MilliCu(15_000));
    assert_eq!(
        account.monitor.as_ref().unwrap().local_reserved_mcu,
        MilliCu(6_500)
    );
}

#[test]
fn a_connection_is_loopback_only_and_needs_an_active_lease() {
    let mut w = sent();
    refused(
        w.open_connection("l1", "c1", "http://127.0.0.1:9000/x", T0),
        "not active",
    );
    for url in [
        "https://proxy.example.com/x",
        "http://127.0.0.1:9000/x?token=abc",
        "http://user@127.0.0.1:9000/x",
        "http://127.0.0.1.example.com:9000/x",
    ] {
        refused(w.open_connection("l1", "c1", url, T0), "loopback");
    }
    w.record_runtime_observed(
        "l1",
        &ObservedRuntime {
            runtime_id: "rt-1".into(),
            hardware_key: HardwareSpecKey::from_accelerator(Accelerator::L4Ada).canonical_key(),
            image_version: Some("image-1".into()),
            wall_s: T0 + 3,
            read_removal_seq: 0,
        },
    )
    .unwrap();
    w.mark_runtime_active("l1", None, T0 + 4).unwrap();
    w.open_connection("l1", "c1", "http://127.0.0.1:9000/x", T0 + 5)
        .unwrap();
    assert_eq!(
        w.disconnect_connection("l1", Some("other"), T0 + 6)
            .unwrap(),
        0
    );
    assert_eq!(w.disconnect_connection("l1", None, T0 + 6).unwrap(), 1);
    assert_eq!(w.disconnect_connection("l1", None, T0 + 7).unwrap(), 0);
}

/// A stopped L4 lease `l1` whose runtime was seen and whose delete the provider accepted.
/// Returns the queued stop.
fn deleted() -> (LedgerWriter, i64) {
    let mut w = sent();
    w.record_runtime_observed(
        "l1",
        &ObservedRuntime {
            runtime_id: "rt-1".into(),
            hardware_key: L4.into(),
            image_version: Some("image-1".into()),
            wall_s: T0 + 2,
            read_removal_seq: 0,
        },
    )
    .unwrap();
    let stop = stop_l1(&mut w);
    for state in [Op::Intent, Op::Sent, Op::Accepted] {
        w.record_provider_operation(&ProviderOperationRecord {
            lease_id: "l1",
            op_kind: ProviderOpKind::Delete,
            request_id: "delete-1",
            runtime_id: "rt-1",
            operation_name: None,
            state,
            http_status: None,
            wall_s: T0 + 3,
        })
        .unwrap();
    }
    (w, stop)
}

#[test]
fn a_release_and_its_teardown_result_commit_together() {
    let rows = |w: &LedgerWriter| -> Vec<String> {
        let mut statement = w
            .raw_connection()
            .prepare(
                "SELECT gate_id || ' ' || status || ' ' || evidence_summary
                 FROM account_gate_audit_seq WHERE detail = 'lease l1' ORDER BY seq",
            )
            .unwrap();
        statement
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    // A result that cannot be saved also keeps the lease unreleased.
    let (mut w, stop) = deleted();
    w.raw_connection()
        .execute_batch(
            "CREATE TEMP TRIGGER refuse_gate BEFORE INSERT ON account_gate_audit_seq
             BEGIN SELECT RAISE(ABORT, 'no gate row'); END;",
        )
        .unwrap();
    let release = |w: &mut LedgerWriter| {
        w.ack_stop_outbox_and_confirm_release(stop, ReleaseEvidence::VerifiedAbsent, T0 + 903)
    };
    refused(release(&mut w), "no gate row");
    assert_eq!(lease_state(&w, "l1"), "STOP_REQUESTED");
    assert_eq!(w.pending_stop_effects().unwrap().len(), 1);

    w.raw_connection()
        .execute_batch("DROP TRIGGER refuse_gate")
        .unwrap();
    release(&mut w).unwrap();
    // The stop was recorded at T0 + 3, so the teardown took 900 s.
    assert_eq!(rows(&w), ["G1 PASS runtime teardown confirmed in 900s"]);
}

/// [`deleted`], with the release of it confirmed at T0 + 10.
fn released() -> LedgerWriter {
    let (mut w, stop) = deleted();
    w.ack_stop_outbox_and_confirm_release(stop, ReleaseEvidence::VerifiedAbsent, T0 + 10)
        .unwrap();
    w
}

/// The inventory of `profile` lists the removed runtime `rt-1`.
fn lists_again(
    w: &mut LedgerWriter,
    profile: &str,
    who: char,
    read_removal_seq: i64,
    wall_s: i64,
) -> bool {
    w.record_unowned_runtime(profile, &subject(who), "rt-1", L4, read_removal_seq, wall_s)
        .unwrap()
}

#[test]
fn each_appearance_of_a_removed_runtime_queues_its_own_delete() {
    let mut w = released();
    let after_release = w.current_removal_seq().unwrap();
    // A read from before the release can hold the old list.
    assert!(!lists_again(&mut w, "per", 'a', after_release - 1, T0 + 20));
    assert!(lists_again(&mut w, "per", 'a', after_release, T0 + 20));
    assert!(
        !lists_again(&mut w, "per", 'a', after_release, T0 + 20),
        "queued"
    );
    let first = w.pending_stop_effects().unwrap()[0].outbox_id;
    w.confirm_reappeared_removal(first, T0 + 20).unwrap();
    let after_removal = w.current_removal_seq().unwrap();
    assert_eq!(after_removal, after_release + 1);

    // A read that started before the removal can hold the old list, however late its answer.
    assert!(!lists_again(&mut w, "per", 'a', after_release, T0 + 500));
    // The record of the second appearance has the same second as the first one.
    assert!(lists_again(&mut w, "per", 'a', after_removal, T0 + 20));
    let second = w.pending_stop_effects().unwrap();
    assert_eq!(second.len(), 1);
    assert_ne!(second[0].outbox_id, first);
    assert_eq!(second[0].status, "PENDING");
    let keys: String = scalar(
        w.raw_connection(),
        "SELECT group_concat(idempotency_key, ' ') FROM effect_outbox
         WHERE json_extract(payload_json, '$.reappeared')",
    );
    assert_eq!(keys, "reappeared:rt-1:1 reappeared:rt-1:2");
}

#[test]
fn a_runtime_id_of_another_profile_or_account_is_not_a_reappearance() {
    let mut w = released();
    let read = w.current_removal_seq().unwrap();
    for (profile, who) in [("lsc", 'b'), ("per", 'b'), ("lsc", 'a')] {
        assert!(
            !lists_again(&mut w, profile, who, read, T0 + 20),
            "{profile} {who}"
        );
    }
    assert!(w.pending_stop_effects().unwrap().is_empty());
    assert!(lists_again(&mut w, "per", 'a', read, T0 + 20));
}

#[test]
fn a_window_does_not_settle_while_a_removed_runtime_is_there_again() {
    let mut w = released();
    let read = w.current_removal_seq().unwrap();
    assert!(lists_again(&mut w, "per", 'a', read, T0 + 20));
    let settle = |w: &mut LedgerWriter, wall_s| {
        let mut window = window("w", 'a', &[("l1", 500)], 400);
        window.wall_s = wall_s;
        w.settle_window_and_release(&window)
    };
    refused(settle(&mut w, T0 + 3_000), "still being removed");
    let stop = w.pending_stop_effects().unwrap()[0].outbox_id;
    w.confirm_reappeared_removal(stop, T0 + 3_000).unwrap();
    assert_eq!(
        w.subject_removals(&subject('a')).unwrap(),
        SubjectRemovals {
            pending: false,
            latest_reappeared_removal_wall_s: Some(T0 + 3_000),
        }
    );
    refused(settle(&mut w, T0 + 4_199), "cooldown");
    assert_eq!(lease_state(&w, "l1"), "SETTLING");
    settle(&mut w, T0 + 4_200).unwrap();
    assert_eq!(lease_state(&w, "l1"), "RELEASED");
}

#[test]
fn an_eligibility_refresh_keeps_the_calibrated_rate() {
    let mut w = simulation();
    let l4 = HardwareSpecKey::from_accelerator(Accelerator::L4Ada);
    let row = |w: &LedgerWriter| -> (bool, bool, Option<i64>) {
        w.raw_connection()
            .query_row(
                "SELECT eligible, allocatable, calibrated_rate_mcu_h FROM hardware_catalog",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    };
    let listed = |w: &mut LedgerWriter, specs: &[(HardwareSpecKey, bool)], wall_s| {
        w.upsert_account_hardware_eligibility("per", &subject('a'), specs, wall_s)
            .unwrap();
    };
    listed(&mut w, &[(l4.clone(), true)], T0);
    assert_eq!(row(&w), (true, false, None));
    w.record_calibrated_rate(&l4.canonical_key(), MilliCu(3_000), Some(23_034), T0)
        .unwrap();
    assert_eq!(row(&w), (true, true, Some(3_000)));
    listed(&mut w, &[(l4.clone(), true)], T0 + 1);
    assert_eq!(row(&w), (true, true, Some(3_000)));
    // A specification that the provider no longer lists is not eligible.
    listed(&mut w, &[], T0 + 2);
    assert_eq!(row(&w), (false, false, Some(3_000)));
}

#[test]
fn a_runtime_that_no_lease_asked_for_is_noted_as_external() {
    let mut w = sent();
    for wall_s in [T0, T0 + 60] {
        // The second ID belongs to the create on the wire, so it is not external.
        for runtime_id in ["external", "rt-1"] {
            w.record_unowned_runtime(
                "per",
                &subject('a'),
                runtime_id,
                "VARIANT_GPU/L4/SHAPE_STANDARD",
                0,
                wall_s,
            )
            .unwrap();
        }
    }
    let rows: (i64, String, String, i64) = w
        .raw_connection()
        .query_row(
            "SELECT COUNT(*), MAX(runtime_id), MAX(state), MAX(last_seen_wall_s) FROM runtimes",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        rows,
        (1, "external".into(), "UNOWNED_EXTERNAL".into(), T0 + 60)
    );
}

#[test]
fn a_queued_stop_of_a_released_lease_is_closed() {
    let mut w = sent();
    let stop = stop_l1(&mut w);
    w.close_stop_effect(stop, T0 + 4).unwrap();
    assert_eq!(w.pending_stop_effects().unwrap().len(), 1, "still open");
    w.record_create_refusal("l1", Some(400), T0 + 5).unwrap();
    w.ack_stop_outbox_and_confirm_release(stop, ReleaseEvidence::VerifiedAbsent, T0 + 6)
        .unwrap();
    w.raw_connection()
        .execute(
            "UPDATE effect_outbox SET status = 'PENDING' WHERE outbox_id = ?1",
            [stop],
        )
        .unwrap();
    w.close_stop_effect(stop, T0 + 7).unwrap();
    assert!(w.pending_stop_effects().unwrap().is_empty());
}

#[test]
fn snapshot_surfaces_trusted_v6_account_gates_and_marks_expired_ones_stale() {
    let mut w = simulation();
    let alice = subject('a');
    w.raw_connection()
        .execute(
            "UPDATE accounts SET verified_subject_id = ?1 WHERE profile_id = 'per'",
            [&alice],
        )
        .unwrap();

    for (gate_id, hw, img, exp, src) in [
        (
            "G1",
            Some(L4),
            None,
            Some(T0 + 30 * 86_400),
            TrustedGateSource::CalibrationExecutor,
        ),
        (
            "G4",
            Some(L4),
            Some("image-7"),
            Some(T0 + 3_600),
            TrustedGateSource::DaemonInternal,
        ),
        (
            "G11",
            Some(L4),
            None,
            Some(T0 + 100),
            TrustedGateSource::CalibrationExecutor,
        ),
    ] {
        w.record_gate_evidence_v6(&GateEvidenceRecord {
            profile_id: "per",
            gate_id,
            status: GateStatus::Pass,
            tail_s_unlocked: None,
            evidence_summary: "verified",
            detail: "trusted v6 gate",
            verified_wall_s: T0,
            verified_subject_id: &alice,
            hardware_key: hw,
            image_version: img,
            policy_rev: GATE_POLICY_REV,
            expires_wall_s: exp,
            evidence_hash: "sha256-hash",
            source: src,
        })
        .unwrap();
    }

    // Wrong policy_rev and legacy row without source must not alter snapshot gates.
    w.record_gate_evidence_v6(&GateEvidenceRecord {
        profile_id: "per",
        gate_id: "G2",
        status: GateStatus::Pass,
        tail_s_unlocked: None,
        evidence_summary: "wrong rev",
        detail: "wrong rev",
        verified_wall_s: T0 + 1,
        verified_subject_id: &alice,
        hardware_key: None,
        image_version: None,
        policy_rev: GATE_POLICY_REV + 1,
        expires_wall_s: Some(T0 + 1_000),
        evidence_hash: "sha256-hash",
        source: TrustedGateSource::DaemonInternal,
    })
    .unwrap();
    w.record_account_gate("per", "G3", GateStatus::Pass, None, "legacy", "legacy", T0 + 2)
        .unwrap();

    let read_at = |wall_s: i64| {
        crate::snapshot::read_snapshot_from_conn(
            w.raw_connection(),
            1,
            wall_s,
            true,
            ultra_contract::DoctorReport {
                checked_wall_s: wall_s,
                all_passed: true,
                mac_loopback_ok: true,
                checks: vec![],
            },
            std::time::Instant::now(),
        )
        .unwrap()
    };

    let live = read_at(T0 + 10);
    let gate_status = |snap: &ultra_contract::CockpitSnapshot, id: &str| {
        snap.gates.iter().find(|g| g.gate_id == id).unwrap().status
    };
    assert_eq!(gate_status(&live, "G1"), GateStatus::Pass);
    assert_eq!(gate_status(&live, "G4"), GateStatus::Pass);
    assert_eq!(gate_status(&live, "G11"), GateStatus::Pass);
    assert_eq!(gate_status(&live, "G2"), GateStatus::Pending);
    assert_eq!(gate_status(&live, "G3"), GateStatus::Pending);
    assert!(live.accounts[0].g1_passed);
    assert!(live.accounts[0].g11_passed);

    // Once G11 reaches expires_wall_s, snapshot projects it as Stale and clears g11_passed.
    let expired = read_at(T0 + 100);
    assert_eq!(gate_status(&expired, "G1"), GateStatus::Pass);
    assert_eq!(gate_status(&expired, "G4"), GateStatus::Pass);
    assert_eq!(gate_status(&expired, "G11"), GateStatus::Stale);
    assert!(expired.accounts[0].g1_passed);
    assert!(!expired.accounts[0].g11_passed);
}

#[test]
fn snapshot_admission_banner_and_socket_evidence_reflect_v6_calibration_state() {
    use ultra_contract::{AdmissionBannerState, SocketEvidenceState};
    let mut w = simulation();
    let alice = subject('a');
    w.raw_connection()
        .execute(
            "UPDATE accounts SET verified_subject_id = ?1 WHERE profile_id = 'per'",
            [&alice],
        )
        .unwrap();

    let read_at = |w: &LedgerWriter, wall_s: i64, mac_loopback_ok: bool| {
        crate::snapshot::read_snapshot_from_conn(
            w.raw_connection(),
            1,
            wall_s,
            true,
            ultra_contract::DoctorReport {
                checked_wall_s: wall_s,
                all_passed: mac_loopback_ok,
                mac_loopback_ok,
                checks: vec![],
            },
            std::time::Instant::now(),
        )
        .unwrap()
    };

    // 1. Fresh v6 ledger with fresh verified balance but no C1 gates yet.
    w.record_colab_check_for_profile("per", &check(T0 + 10, Some('a'), Some(1_400_000)))
        .unwrap();
    let initial = read_at(&w, T0 + 10, true);
    assert_eq!(initial.admission_state, AdmissionBannerState::Blocked);
    assert_eq!(
        initial.admission_reason,
        "Calibration required (run C1 to unlock launches)."
    );
    assert_eq!(initial.colab_socket_evidence, SocketEvidenceState::Unknown);

    // 2. Trusted v6 G1/G4/G11 PASS + calibrated allocatable L4 -> Allow + Pass socket evidence.
    let g4_summary =
        "12 listening socket(s), loopback + allowlisted Colab sockets only: tcp6:[::]:8080";
    for (gate_id, hw, img, summary, exp) in [
        ("G1", Some(L4), None, "teardown in 2s", Some(T0 + 30 * 86_400)),
        ("G4", Some(L4), Some("2026.10"), g4_summary, Some(T0 + 3_600)),
        ("G11", Some(L4), None, "3140 mCU/h", Some(T0 + 100)),
    ] {
        w.record_gate_evidence_v6(&GateEvidenceRecord {
            profile_id: "per",
            gate_id,
            status: GateStatus::Pass,
            tail_s_unlocked: None,
            evidence_summary: summary,
            detail: "trusted v6 gate",
            verified_wall_s: T0 + 10,
            verified_subject_id: &alice,
            hardware_key: hw,
            image_version: img,
            policy_rev: GATE_POLICY_REV,
            expires_wall_s: exp,
            evidence_hash: "sha256-hash",
            source: TrustedGateSource::CalibrationExecutor,
        })
        .unwrap();
    }
    let key = HardwareSpecKey::from_accelerator(Accelerator::L4Ada);
    let entry = HardwareCatalogEntry::new(key, true, Some((MilliCu(3_140), T0 + 10)), Some(23_034));
    w.upsert_hardware_catalog(&entry, T0 + 10).unwrap();

    let ready = read_at(&w, T0 + 10, true);
    assert_eq!(ready.admission_state, AdmissionBannerState::Allow);
    assert_eq!(
        ready.admission_reason,
        "Interactive launches ready on PER (L4 3.140 CU/h)."
    );
    assert_eq!(ready.colab_socket_evidence, SocketEvidenceState::Pass);
    assert_eq!(ready.colab_socket_detail, g4_summary);

    // 3. G11 expired -> Blocked (Calibration required...).
    w.record_colab_check_for_profile("per", &check(T0 + 100, Some('a'), Some(1_400_000)))
        .unwrap();
    let g11_expired = read_at(&w, T0 + 100, true);
    assert_eq!(g11_expired.admission_state, AdmissionBannerState::Blocked);
    assert_eq!(
        g11_expired.admission_reason,
        "Calibration required (run C1 to unlock launches)."
    );
    assert_eq!(g11_expired.colab_socket_evidence, SocketEvidenceState::Pass);

    // 4. G4 expired -> SocketEvidenceState::Stale.
    w.record_colab_check_for_profile("per", &check(T0 + 3_600, Some('a'), Some(1_400_000)))
        .unwrap();
    let g4_expired = read_at(&w, T0 + 3_600, true);
    assert_eq!(g4_expired.colab_socket_evidence, SocketEvidenceState::Stale);

    // 5. Newer G4 FAIL -> Violation + Blocked.
    w.record_gate_evidence_v6(&GateEvidenceRecord {
        profile_id: "per",
        gate_id: "G4",
        status: GateStatus::Fail,
        tail_s_unlocked: None,
        evidence_summary: "unexpected listener tcp:0.0.0.0:22",
        detail: "trusted v6 gate",
        verified_wall_s: T0 + 3_610,
        verified_subject_id: &alice,
        hardware_key: Some(L4),
        image_version: Some("2026.10"),
        policy_rev: GATE_POLICY_REV,
        expires_wall_s: Some(T0 + 7_200),
        evidence_hash: "sha256-hash-fail",
        source: TrustedGateSource::CalibrationExecutor,
    })
    .unwrap();
    w.record_colab_check_for_profile("per", &check(T0 + 3_610, Some('a'), Some(1_400_000)))
        .unwrap();
    let g4_fail = read_at(&w, T0 + 3_610, true);
    assert_eq!(g4_fail.colab_socket_evidence, SocketEvidenceState::Violation);
    assert_eq!(g4_fail.admission_state, AdmissionBannerState::Blocked);
    assert_eq!(
        g4_fail.admission_reason,
        "Colab socket violation (G4 FAIL)."
    );

    // 6. mac_loopback_ok == false takes priority over G4 FAIL.
    let loopback_fail = read_at(&w, T0 + 3_610, false);
    assert_eq!(loopback_fail.admission_state, AdmissionBannerState::Blocked);
    assert_eq!(loopback_fail.admission_reason, "Mac loopback check failed.");

    // 7. reconciliation_pending == 1 takes highest priority.
    w.raw_connection()
        .execute("UPDATE ledger_state SET reconciliation_pending = 1 WHERE id = 1", [])
        .unwrap();
    let recon = read_at(&w, T0 + 3_610, false);
    assert_eq!(recon.admission_state, AdmissionBannerState::Blocked);
    assert_eq!(recon.admission_reason, "Reconciliation pending.");
}

// ---------------------------------------------------------------------------
// Hardening: lane parity, immutability, send deadlines, nonces and account gates
// ---------------------------------------------------------------------------

#[test]
fn a_lane_holds_only_hardware_of_its_own_kind() {
    let w = simulation();
    let conn = w.raw_connection();
    let insert = |lane: &str, hardware: &str| {
        conn.execute(
            "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state,
                rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label,
                verified_subject_id, hardware_key)
             VALUES ('x', 'x', ?1, ?2, 'L4', 'RESERVED', 1, 600, 960, 9, 1, 'x', ?3, ?4)",
            params![OWNER, lane, subject('a'), hardware],
        )
    };
    for (lane, hardware) in [
        ("GPU", "VARIANT_TPU/V5E1/SHAPE_STANDARD"),
        ("TPU", "VARIANT_GPU/L4/SHAPE_STANDARD"),
        // `LIKE` would accept both of these.
        ("GPU", "variant_gpu/L4/SHAPE_STANDARD"),
        ("GPU", "VARIANT-GPU/L4/SHAPE_STANDARD"),
    ] {
        refused(insert(lane, hardware), "CHECK constraint failed");
    }
    insert("TPU", "VARIANT_TPU/V5E1/SHAPE_STANDARD").unwrap();
}

#[test]
fn lease_identity_reservation_and_release_time_cannot_change() {
    let mut w = sent();
    let conn = w.raw_connection();
    for set in [
        "profile_id = 'lsc'",
        "verified_subject_id = printf('%064d', 1)",
        "owner_id = 'ultra-cockpit'",
        "lane = 'TPU'",
        "hardware_key = 'VARIANT_GPU/G4/SHAPE_STANDARD'",
        "workload_profile = 'CALIBRATION'",
        "ttl_s = ttl_s + 1",
        "tail_s = tail_s + 1",
        "reserved_mcu = reserved_mcu - 1",
        "created_wall_s = created_wall_s + 1",
        // A lower rate passes each other rule, so only the identity rule can refuse it.
        "rate_max_mcu_h = rate_max_mcu_h - 1",
        "deadline_wall_s = 1",
        "deadline_monotonic_ns = 1",
        "quarantined = 1",
        "sleep_policy = 'KEEP_RUNNING'",
    ] {
        refused(
            conn.execute(&format!("UPDATE leases SET {set}"), []),
            "immutable",
        );
    }
    // Values that the daemon learns later stay writable.
    conn.execute(
        "UPDATE leases SET runtime_id = 'rt-1', image_version = 'image-1',
                stop_requested_wall_s = 2",
        [],
    )
    .unwrap();
    // The release time is written one time.
    w.record_stop_selected("k", &["l1".to_string()], "test", T0 + 3)
        .unwrap();
    let conn = w.raw_connection();
    conn.execute(
        "UPDATE leases SET state = 'RELEASE_CONFIRMED', release_confirmed_wall_s = ?1",
        params![T0 + 4],
    )
    .unwrap();
    for set in [
        "release_confirmed_wall_s = release_confirmed_wall_s + 1",
        "release_confirmed_wall_s = NULL",
    ] {
        refused(
            conn.execute(&format!("UPDATE leases SET {set}"), []),
            "immutable",
        );
    }
}

#[test]
fn a_create_past_its_deadline_is_voided_before_the_send() {
    // The wall clock, then the continuous clock.
    for (deadline, column, wall_s, monotonic_ns) in [
        ((Some(T0 + 10), None), "deadline_wall_s", T0 + 10, 0),
        ((None, Some(1_000)), "deadline_monotonic_ns", T0 + 2, 1_000),
    ] {
        let mut w = reserved_until(deadline);
        w.record_provider_operation(&create_step("l1", Op::Intent))
            .unwrap();
        assert_eq!(
            w.begin_create_send("l1", wall_s, monotonic_ns).unwrap(),
            CreateSend::PastDeadline,
            "{column}"
        );
        assert_eq!(lease_state(&w, "l1"), "VOIDED", "{column}");
        let conn = w.raw_connection();
        let op: String = scalar(conn, "SELECT state FROM provider_operations");
        assert_eq!(op, "INTENT", "nothing was marked as sent");
        let start: String = scalar(conn, "SELECT status FROM effect_outbox");
        assert_eq!(start, "ACKED");
    }
}

#[test]
fn a_create_retry_past_the_deadline_changes_nothing() {
    let mut w = reserved_until((Some(T0 + 20), None));
    w.record_provider_operation(&create_step("l1", Op::Intent))
        .unwrap();
    w.begin_create_send("l1", T0 + 2, 0).unwrap();
    w.record_create_resolution(
        "l1",
        &CreateResolution::Ambiguous { http_status: None },
        T0 + 3,
    )
    .unwrap();
    assert_eq!(
        w.record_create_retry("l1", T0 + 20, 0).unwrap(),
        CreateSend::PastDeadline
    );
    // An earlier attempt left the Mac, so the lease is not voided here.
    assert_eq!(lease_state(&w, "l1"), "STARTING");
    let updated: i64 = scalar(
        w.raw_connection(),
        "SELECT updated_wall_s FROM provider_operations",
    );
    assert_eq!(updated, T0 + 3);
    assert_eq!(
        w.record_create_retry("l1", T0 + 19, 0).unwrap(),
        CreateSend::Send { removal_seq: 0 }
    );
}

#[test]
fn an_approval_nonce_is_used_one_time_and_stays_used() {
    let mut w = simulation();
    assert!(w.consume_human_nonce("n-1", T0, 300).unwrap());
    // Long after its expiry, after a jump ahead and after the correction.
    for at in [T0, T0 + 300, T0 + 601, T0 + 86_400, T0] {
        assert!(!w.consume_human_nonce("n-1", at, 300).unwrap(), "{at}");
    }
    assert!(w.consume_human_nonce("n-2", T0 + 86_400, 300).unwrap());
    let rows: i64 = scalar(w.raw_connection(), "SELECT COUNT(*) FROM human_auth_nonces");
    assert_eq!(rows, 2);
}

#[test]
fn a_failure_on_one_hardware_is_not_hidden_by_a_pass_on_another() {
    const A100: &str = "VARIANT_GPU/A100/SHAPE_STANDARD";
    let mut w = simulation();
    let alice = subject('a');
    let record = |w: &mut LedgerWriter, gate_id, hardware, status| {
        let mut row = evidence(gate_id, &alice);
        row.hardware_key = Some(hardware);
        row.status = status;
        row.policy_rev = GATE_POLICY_REV;
        w.record_gate_evidence_v6(&row).unwrap();
    };
    let account = |w: &LedgerWriter| {
        let snapshot = crate::snapshot::read_snapshot_from_conn(
            w.raw_connection(),
            1,
            T0,
            true,
            ultra_contract::DoctorReport {
                checked_wall_s: T0,
                all_passed: true,
                mac_loopback_ok: true,
                checks: vec![],
            },
            std::time::Instant::now(),
        )
        .unwrap();
        (
            snapshot.accounts[0].g1_passed,
            snapshot.accounts[0].g11_passed,
        )
    };
    record(&mut w, "G1", L4, GateStatus::Pass);
    record(&mut w, "G11", L4, GateStatus::Pass);
    // No verified identity yet: the evidence belongs to nobody that the account can show.
    assert_eq!(account(&w), (false, false));
    w.raw_connection()
        .execute(
            "UPDATE accounts SET verified_subject_id = ?1 WHERE profile_id = 'per'",
            [&alice],
        )
        .unwrap();
    assert_eq!(account(&w), (true, true));

    record(&mut w, "G1", L4, GateStatus::Fail);
    record(&mut w, "G1", A100, GateStatus::Pass);
    assert_eq!(account(&w), (false, true), "L4 still fails");
    record(&mut w, "G1", L4, GateStatus::Pass);
    assert_eq!(account(&w), (true, true));
}

#[test]
fn a_gate_display_never_hides_a_result_of_other_hardware() {
    const A100: &str = "VARIANT_GPU/A100/SHAPE_STANDARD";
    let alice = subject('a');
    // The status of the L4 row and of the newer A100 row, and what the account shows.
    for (l4, a100, expires, shown) in [
        (GateStatus::Pass, GateStatus::Pass, T0 + 100, GateStatus::Pass),
        (GateStatus::Pass, GateStatus::Pending, T0 + 100, GateStatus::Pending),
        (GateStatus::Fail, GateStatus::Pass, T0 + 100, GateStatus::Fail),
        // The L4 pass is expired.
        (GateStatus::Pass, GateStatus::Pass, T0, GateStatus::Stale),
        (GateStatus::Pending, GateStatus::Fail, T0 + 100, GateStatus::Fail),
    ] {
        let mut w = simulation();
        w.raw_connection()
            .execute(
                "UPDATE accounts SET verified_subject_id = ?1 WHERE profile_id = 'per'",
                [&alice],
            )
            .unwrap();
        for (hardware, status, expires) in [(L4, l4, expires), (A100, a100, T0 + 100)] {
            let mut row = evidence("G1", &alice);
            row.hardware_key = Some(hardware);
            row.status = status;
            row.policy_rev = GATE_POLICY_REV;
            row.expires_wall_s = Some(expires);
            w.record_gate_evidence_v6(&row).unwrap();
        }
        let snapshot = crate::snapshot::read_snapshot_from_conn(
            w.raw_connection(),
            1,
            T0,
            true,
            ultra_contract::DoctorReport {
                checked_wall_s: T0,
                all_passed: true,
                mac_loopback_ok: true,
                checks: vec![],
            },
            std::time::Instant::now(),
        )
        .unwrap();
        let case = format!("{l4:?} {a100:?} {expires}");
        let gate = snapshot.gates.iter().find(|g| g.gate_id == "G1").unwrap();
        assert_eq!(gate.status, shown, "{case}");
        assert_eq!(
            snapshot.accounts[0].g1_passed,
            shown == GateStatus::Pass,
            "{case}"
        );
    }
}

#[test]
fn a_person_closes_a_quarantined_migrated_lease_and_frees_its_lane() {
    for state in ["ACTIVE", "STOP_REQUESTED", "SETTLING"] {
        let dir = Scratch::new("quarantine-exit");
        let path = dir.0.join("cockpit.db");
        {
            let conn = v5_ledger();
            conn.execute(
                "INSERT INTO owner_budgets(owner_id, colab_limit_mcu, gcp_limit_uusd,
                    flow_video_limit, flow_music_limit) VALUES (?1, 460000, 0, 0, 0)",
                [OWNER],
            )
            .unwrap();
            let settling = state == "SETTLING";
            let first = if settling { "ACTIVE" } else { state };
            v5_lease(&conn, "old", "per", "L4", first, 2_977);
            if settling {
                conn.execute_batch(
                    "UPDATE leases SET state = 'RELEASE_CONFIRMED', release_confirmed_wall_s = 200;
                     UPDATE leases SET state = 'SETTLING';",
                )
                .unwrap();
            }
            conn.execute("VACUUM INTO ?1", [path.to_str().unwrap()])
                .unwrap();
        }
        let mut w = LedgerWriter::open_file(&path, OpenMode::ExistingOnly, T0).unwrap();
        let pending = |w: &LedgerWriter| -> i64 {
            scalar(
                w.raw_connection(),
                "SELECT reconciliation_pending FROM ledger_state",
            )
        };
        assert_eq!(pending(&w), 1, "{state}");

        refused(w.confirm_ambiguous_absent("old", " ", T0), "needs a note");
        w.confirm_ambiguous_absent("old", "checked in Colab", T0)
            .unwrap();
        assert_eq!(lease_state(&w, "old"), "RELEASED", "{state}");
        assert_eq!(pending(&w), 0, "{state}");
        let audit: String = scalar(
            w.raw_connection(),
            "SELECT severity || ' ' || summary FROM audit_events ORDER BY event_id DESC LIMIT 1",
        );
        assert_eq!(
            audit,
            "CRITICAL Lease old: quarantined lease closed by hand: checked in Colab"
        );
        // The GPU lane is free again.
        Row::new("next", Accelerator::L4Ada, "RESERVED")
            .insert(w.raw_connection())
            .unwrap();
    }
}

// ---------------------------------------------------------------------------
// Removal sequence, atomic observation and the global live rate
// ---------------------------------------------------------------------------

/// A successful check of `who` with this live rate and nothing listed.
fn rated(wall_s: i64, who: char, rate_mcu_h: i64) -> ColabCheck {
    let mut read = check(wall_s, Some(who), Some(1_400_000));
    if let Some(reading) = read.reading.as_mut() {
        reading.rate_mcu_h = MilliCu(rate_mcu_h);
    }
    read
}

fn live_rate(w: &LedgerWriter, who: char, own: i64, now: i64) -> i64 {
    combined_live_rate_in(
        w.raw_connection(),
        &[],
        Some(&subject(who)),
        MilliCu(own),
        now,
    )
    .unwrap()
    .0
}

#[test]
fn a_profile_of_the_same_google_account_never_lowers_the_live_rate() {
    // Both profiles read in one second. The higher rate counts, whichever profile holds it.
    for (per, lsc) in [(1_000, 17_000), (17_000, 1_000)] {
        let mut w = simulation();
        w.record_colab_check_for_profile("per", &rated(T0, 'a', per))
            .unwrap();
        w.record_colab_check_for_profile("lsc", &rated(T0, 'a', lsc))
            .unwrap();
        // Also the own rate of the requester is a floor.
        for own in [per, lsc] {
            assert_eq!(live_rate(&w, 'a', own, T0), 17_000, "{per} {lsc} {own}");
        }
    }
    // A later, lower reading of the other profile does not lower the rate of the requester.
    let mut w = simulation();
    w.record_colab_check_for_profile("per", &rated(T0, 'a', 17_000))
        .unwrap();
    w.record_colab_check_for_profile("lsc", &rated(T0 + 1, 'a', 1_000))
        .unwrap();
    assert_eq!(live_rate(&w, 'a', 17_000, T0 + 2), 17_000);
}

#[test]
fn a_failed_check_does_not_remove_the_burn_of_another_account() {
    let mut w = simulation();
    w.record_colab_check_for_profile("lsc", &rated(T0, 'b', 17_000))
        .unwrap();
    let mut failed = check(T0 + 600, Some('b'), None);
    failed.issue = Some(ColabIssue::Timeout);
    w.record_colab_check_for_profile("lsc", &failed).unwrap();
    // The other account counts for 900 s after its last successful check.
    assert_eq!(live_rate(&w, 'a', 1_000, T0 + 900), 18_000);
    assert_eq!(live_rate(&w, 'a', 1_000, T0 + 901), 1_000);
}

#[test]
fn an_observation_that_cannot_reconcile_stores_no_balance() {
    let mut w = released();
    w.raw_connection()
        .execute_batch(
            "CREATE TEMP TRIGGER refuse_delete BEFORE INSERT ON effect_outbox
             BEGIN SELECT RAISE(ABORT, 'no delete row'); END;",
        )
        .unwrap();
    let checks = |w: &LedgerWriter| -> i64 {
        scalar(w.raw_connection(), "SELECT COUNT(*) FROM colab_checks")
    };
    let before = checks(&w);
    let read = ProfileReconcile {
        verified_subject_id: subject('a'),
        verified_email_hash: None,
        specs: None,
        runtimes: vec![("rt-1".into(), L4.into())],
        read_removal_seq: w.current_removal_seq().unwrap(),
    };
    let record = |w: &mut LedgerWriter| {
        w.record_profile_observation_and_reconcile("per", &rated(T0 + 20, 'a', 0), Some(&read))
    };
    refused(record(&mut w), "no delete row");
    assert_eq!(
        checks(&w),
        before,
        "the balance commits only with the delete"
    );

    w.raw_connection()
        .execute_batch("DROP TRIGGER refuse_delete")
        .unwrap();
    assert!(record(&mut w).unwrap(), "the runtime appeared again");
    assert_eq!(checks(&w), before + 1);
    assert!(w.subject_removals(&subject('a')).unwrap().pending);
}

#[test]
fn a_wake_sighting_from_before_the_removal_leaves_the_release_alone() {
    let mut w = released();
    let after_release = w.current_removal_seq().unwrap();
    let sighting = |read_removal_seq| ObservedRuntime {
        runtime_id: "rt-1".into(),
        hardware_key: L4.into(),
        image_version: Some("image-1".into()),
        wall_s: T0 + 20,
        read_removal_seq,
    };
    let runtime_state =
        |w: &LedgerWriter| -> String { scalar(w.raw_connection(), "SELECT state FROM runtimes") };

    assert!(
        !w.record_runtime_observed("l1", &sighting(after_release - 1))
            .unwrap()
    );
    assert_eq!(lease_state(&w, "l1"), "SETTLING");
    assert_eq!(runtime_state(&w), "REMOVAL_CONFIRMED");
    assert!(w.pending_stop_effects().unwrap().is_empty());

    // A request after the removal shows the runtime again. `STOPPING` comes with its delete,
    // and a second sighting queues no second one.
    for _ in 0..2 {
        assert!(
            w.record_runtime_observed("l1", &sighting(after_release))
                .unwrap()
        );
        assert_eq!(lease_state(&w, "l1"), "SETTLING");
        assert_eq!(runtime_state(&w), "STOPPING");
        let effects = w.pending_stop_effects().unwrap();
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].effect_kind, "EMERGENCY_KILL");
        assert_eq!(effects[0].status, "PENDING");
    }
}

#[test]
fn a_deadline_before_the_send_keeps_the_calibration_approval() {
    let mut w = reserved_until((Some(T0 + 10), None));
    let mut calibration = approval("cal");
    calibration.kind = ApprovalKind::Calibration;
    calibration.workload = WorkloadProfile::Calibration;
    calibration.diagnostic_sha256 = Some(subject('d'));
    w.issue_approval(&calibration).unwrap();
    w.raw_connection()
        .execute("UPDATE leases SET approval_id = 'cal'", [])
        .unwrap();
    w.record_provider_operation(&create_step("l1", Op::Intent))
        .unwrap();

    let sent = w.begin_create_send("l1", T0 + 10, 0).unwrap();
    assert_eq!(sent, CreateSend::PastDeadline);
    assert_eq!(lease_state(&w, "l1"), "VOIDED");
    let record = w.approval_record("cal").unwrap().unwrap();
    assert_eq!(record.revoked_wall_s, None);
    assert_eq!(record.consumed_by_lease_id, None);
}

#[test]
fn a_g4_failure_of_one_image_stays_beside_a_pass_of_another() {
    let mut w = simulation();
    let alice = subject('a');
    w.raw_connection()
        .execute(
            "UPDATE accounts SET verified_subject_id = ?1 WHERE profile_id = 'per'",
            [&alice],
        )
        .unwrap();
    for (image, status) in [("image-a", GateStatus::Fail), ("image-b", GateStatus::Pass)] {
        let mut row = evidence("G4", &alice);
        row.status = status;
        row.image_version = Some(image);
        row.policy_rev = GATE_POLICY_REV;
        row.expires_wall_s = Some(T0 + 3_600);
        w.record_gate_evidence_v6(&row).unwrap();
    }
    let snapshot = crate::snapshot::read_snapshot_from_conn(
        w.raw_connection(),
        1,
        T0 + 10,
        true,
        ultra_contract::DoctorReport {
            checked_wall_s: T0 + 10,
            all_passed: true,
            mac_loopback_ok: true,
            checks: vec![],
        },
        std::time::Instant::now(),
    )
    .unwrap();
    let g4 = snapshot.gates.iter().find(|g| g.gate_id == "G4").unwrap();
    assert_eq!(g4.status, GateStatus::Fail);
}

// ---------------------------------------------------------------------------
// Round 4: the atomic G11 stop, the fallback and the sleep flag
// ---------------------------------------------------------------------------

#[test]
fn a_refused_gate_failure_rolls_back_its_whole_stop() {
    let mut w = sent();
    let alice = subject('a');
    // G11 evidence without its hardware key is refused at the insert.
    let mut failure = evidence("G11", &alice);
    failure.status = GateStatus::Fail;
    failure.hardware_key = None;
    let ids = ["l1".to_string()];
    let audits = "SELECT COUNT(*) FROM audit_events";
    let before: i64 = scalar(w.raw_connection(), audits);

    refused(
        w.record_stop_with_gate_failure("runaway:l1", &ids, "test", T0 + 3, &failure),
        "partition key",
    );
    assert_eq!(lease_state(&w, "l1"), "STARTING");
    let conn = w.raw_connection();
    for rows in [
        "SELECT COUNT(*) FROM leases WHERE stop_requested_wall_s IS NOT NULL",
        "SELECT COUNT(*) FROM effect_outbox WHERE effect_kind = 'UNASSIGN_RUNTIME'",
        "SELECT COUNT(*) FROM idempotency_keys WHERE idempotency_key = 'stop:runaway:l1'",
    ] {
        assert_eq!(scalar::<i64>(conn, rows), 0, "{rows}");
    }
    assert_eq!(scalar::<i64>(conn, audits), before);
}

#[test]
fn a_sleep_keeps_the_image_change_that_still_needs_g4() {
    let mut w = sent();
    w.raw_connection()
        .execute_batch("UPDATE leases SET state = 'ACTIVE' WHERE lease_id = 'l1'")
        .unwrap();
    assert!(w.mark_lease_image_changed("l1", T0 + 5).unwrap());
    let changed = "SELECT image_changed_wall_s FROM leases WHERE lease_id = 'l1'";
    let slept = "SELECT sleep_reconcile_wall_s FROM leases WHERE lease_id = 'l1'";
    let reconciles = "SELECT COUNT(*) FROM effect_outbox WHERE effect_kind = 'RECONCILE_RUNTIME'";

    for wall_s in [T0 + 400, T0 + 800] {
        w.record_sleep_or_reboot_interruption("boot", 1, 1, wall_s, 300, false)
            .unwrap();
        let conn = w.raw_connection();
        assert_eq!(scalar::<Option<i64>>(conn, changed), Some(T0 + 5));
        assert_eq!(scalar::<Option<i64>>(conn, slept), Some(T0 + 400));
        // A second sleep before the runtime is read again adds no second reconcile.
        assert_eq!(scalar::<i64>(conn, reconciles), 1);
    }
}

#[test]
fn a_stop_on_sleep_lease_that_slept_cannot_become_active() {
    let mut w = sent();
    w.record_runtime_observed(
        "l1",
        &ObservedRuntime {
            runtime_id: "rt-1".into(),
            hardware_key: HardwareSpecKey::from_accelerator(Accelerator::L4Ada).canonical_key(),
            image_version: Some("image-1".into()),
            wall_s: T0 + 3,
            read_removal_seq: 0,
        },
    )
    .unwrap();
    w.record_sleep_or_reboot_interruption("boot", 1, 1, T0 + 400, 300, false)
        .unwrap();
    assert!(
        w.mark_runtime_active("l1", Some("image-1"), T0 + 405)
            .is_err()
    );
    let state: String = scalar(
        w.raw_connection(),
        "SELECT state FROM leases WHERE lease_id = 'l1'",
    );
    assert_eq!(state, "UNKNOWN");
}

#[test]
fn snapshot_reports_settlement_cooldown_countdown_and_post_cooldown_wait() {
    let mut w = sent();
    let release_at = T0 + 10;
    w.record_stop_selected("stop-cooldown", &["l1".to_string()], "test", T0 + 5)
        .unwrap();
    w.raw_connection()
        .execute(
            "UPDATE leases SET state = 'RELEASE_CONFIRMED', release_confirmed_wall_s = ?1 WHERE lease_id = 'l1'",
            params![release_at],
        )
        .unwrap();
    w.raw_connection()
        .execute(
            "UPDATE leases SET state = 'SETTLING' WHERE lease_id = 'l1'",
            [],
        )
        .unwrap();

    let read_at = |wall_s: i64| {
        crate::snapshot::read_snapshot_from_conn(
            w.raw_connection(),
            1,
            wall_s,
            true,
            ultra_contract::DoctorReport {
                checked_wall_s: wall_s,
                all_passed: true,
                mac_loopback_ok: true,
                checks: vec![],
            },
            std::time::Instant::now(),
        )
        .unwrap()
    };

    let during = read_at(release_at + 60);
    assert_eq!(during.settlement.cooldown_remaining_s, Some(1_140));
    assert_eq!(during.settlement.label, "Settlement cooldown (19m 00s left)");
    assert!(during.settlement.awaiting_balance_refresh);
    assert_eq!(
        during.admission_reason,
        "Settlement cooldown (19m 00s left)."
    );

    let after = read_at(release_at + 1_200);
    assert_eq!(after.settlement.cooldown_remaining_s, None);
    assert_eq!(
        after.settlement.label,
        "Awaiting post-cooldown balance read"
    );
    assert!(after.settlement.awaiting_balance_refresh);
    assert_eq!(
        after.admission_reason,
        "Awaiting post-cooldown balance read."
    );
}
