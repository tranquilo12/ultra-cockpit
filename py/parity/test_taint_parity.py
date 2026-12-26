"""Verify parity between Python `taint.py` and the SQLite schema after all migrations.

Covers:
- All 9,216 exhaustive ordered state pairs (96 raw states x 96 raw states)
- The 4,032 non-identity transitions from a valid source to a valid target
  (64 valid states: 64 x 63)
- Parent reclassification guard (art_no_launder rejects upgrading a parent above an existing child)
- Exact integer mCU ceiling parity vs SQLite CHECK constraint (P0-1)
- Schema v6 lease rules: GPU and TPU lanes only, one lane and one 18,000 mCU/h cap over all
  accounts, the permanent stop latch and the anti-bypass rule for VOIDED
"""

from __future__ import annotations

import sqlite3
from pathlib import Path

from taint import all_raw_states, validate_transition

MIGRATIONS_DIR = Path(__file__).resolve().parents[2] / "crates" / "ultra-store" / "migrations"
MIGRATIONS = (
    "0001_initial.sql",
    "0002_live_telemetry.sql",
    "0003_frontier_indexes.sql",
    "0004_colab_monitor.sql",
    "0005_multi_account.sql",
    "0006_runtime_control.sql",
    "0007_agy_account_identity.sql",
    "0008_gce_compute.sql",
)


# One SQL statement and its bound values.
Statement = tuple[str, tuple[object, ...]]


def open_strict_memory_db() -> sqlite3.Connection:
    # A new migration file must be added to the list above, or this check fails.
    assert tuple(sorted(p.name for p in MIGRATIONS_DIR.glob("*.sql"))) == MIGRATIONS
    conn = sqlite3.connect(":memory:", isolation_level=None)
    conn.execute("PRAGMA foreign_keys = ON;")
    conn.execute("PRAGMA recursive_triggers = ON;")
    conn.execute("PRAGMA trusted_schema = OFF;")
    for name in MIGRATIONS:
        # The daemon applies each migration in one transaction.
        sql = (MIGRATIONS_DIR / name).read_text(encoding="utf-8")
        conn.executescript(f"BEGIN IMMEDIATE;\n{sql}\nCOMMIT;")
    assert conn.execute("PRAGMA foreign_key_check").fetchall() == []
    return conn


def refused(
    conn: sqlite3.Connection, needle: str, sql: str, params: tuple[object, ...] = ()
) -> None:
    """The statement must fail for the named reason, not for any reason."""
    try:
        conn.execute(sql, params)
    except sqlite3.IntegrityError as error:
        assert needle in str(error), f"expected {needle!r}, got {error}"
        return
    raise AssertionError(f"statement must be refused ({needle}): {sql}")


def insert_lease(
    lease_id: str,
    *,
    lane: str = "GPU",
    accelerator: str = "L4",
    rate: int = 2_588,
    profile: str = "per",
    subject: str | None = "a" * 64,
    state: str = "RESERVED",
    ttl_s: int = 600,
    tail_s: int = 960,
    reserved: int | None = None,
) -> Statement:
    if reserved is None:
        reserved = (rate * (ttl_s + tail_s) + 3599) // 3600
    sql = (
        "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state, "
        "rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label, profile_id, "
        "verified_subject_id, hardware_key) "
        "VALUES (?, ?, 'owner', ?, ?, ?, ?, ?, ?, ?, 1797000000, 'parity', ?, ?, ?)"
    )
    # The hardware key must name the same kind of device as the lane.
    hardware_key = "VARIANT_TPU/V5E1/SHAPE_STANDARD" if lane == "TPU" else "VARIANT_GPU/G4/SHAPE_STANDARD"

    return sql, (
        lease_id,
        lease_id,
        lane,
        accelerator,
        state,
        rate,
        ttl_s,
        tail_s,
        reserved,
        profile,
        subject,
        hardware_key,
    )


def check_v6_lease_rules() -> int:
    conn = open_strict_memory_db()
    conn.execute(
        "INSERT INTO owner_budgets(owner_id, colab_limit_mcu, gcp_limit_uusd, flow_video_limit, "
        "flow_music_limit) VALUES ('owner', 460000, 0, 0, 0)"
    )
    checks = 0

    def reject(needle: str, statement: str | Statement) -> None:
        nonlocal checks
        sql, params = statement if isinstance(statement, tuple) else (statement, ())
        refused(conn, needle, sql, params)
        checks += 1

    # P0-1 exact integer ceiling, enforced by the rebuilt table.
    def g4_lease(lease_id: str, reserved: int) -> Statement:
        return insert_lease(
            lease_id,
            accelerator="G4",
            rate=12_880,
            ttl_s=1,
            tail_s=5_400,
            reserved=reserved,
        )

    reject("CHECK constraint failed", g4_lease("short", 19_323))
    conn.execute(*g4_lease("g4", 19_324))

    reject("CHECK constraint failed", insert_lease("cpu", lane="CPU", rate=1, state="VOIDED"))
    reject("CHECK constraint failed", insert_lease("anonymous", subject=None))

    # A second account gets no second lane and no second rate cap.
    def lsc_tpu(lease_id: str, accelerator: str, rate: int) -> Statement:
        return insert_lease(
            lease_id,
            lane="TPU",
            accelerator=accelerator,
            rate=rate,
            profile="lsc",
            subject="b" * 64,
        )

    reject(
        "UNIQUE constraint failed",
        insert_lease("lsc-gpu", profile="lsc", subject="b" * 64),
    )
    reject("combined surged rate", lsc_tpu("lsc-v6e", "TPU v6e-1", 7_004))
    conn.execute(*lsc_tpu("lsc-v5e", "TPU v5e-1", 3_554))

    # Anti-bypass rule for VOIDED: only an unsent or definitely refused create.
    conn.execute(
        "INSERT INTO provider_operations(lease_id, op_kind, request_id, runtime_id, state, "
        "created_wall_s, updated_wall_s) VALUES ('g4', 'CREATE', 'r1', 'rt1', 'INTENT', 1, 1)"
    )
    conn.execute("UPDATE provider_operations SET state = 'SENT'")
    void = "UPDATE leases SET state = 'VOIDED' WHERE lease_id = 'g4'"
    reject("anti-void", void)
    reject("illegal provider operation transition", "UPDATE provider_operations SET state = 'INTENT'")
    conn.execute("SAVEPOINT ambiguous")
    conn.execute("UPDATE provider_operations SET state = 'AMBIGUOUS'")
    reject("anti-void", void)
    reject(
        "definite refusal",
        "UPDATE provider_operations SET state = 'FAILED', definite_non_creating_refusal = 1",
    )
    conn.execute("ROLLBACK TO ambiguous")
    conn.execute("RELEASE ambiguous")
    conn.execute("SAVEPOINT refusal")
    conn.execute(
        "UPDATE provider_operations SET state = 'FAILED', definite_non_creating_refusal = 1"
    )
    conn.execute(void)
    reject("terminal lease state", "UPDATE leases SET state = 'RESERVED' WHERE lease_id = 'g4'")
    conn.execute("ROLLBACK TO refusal")
    conn.execute("RELEASE refusal")

    # Permanent stop latch.
    conn.execute(
        "UPDATE leases SET state = 'STOP_REQUESTED', stop_requested_wall_s = 1797000100 "
        "WHERE lease_id = 'g4'"
    )
    conn.execute("UPDATE leases SET state = 'UNKNOWN' WHERE lease_id = 'g4'")
    reject("stop latch", "UPDATE leases SET state = 'ACTIVE' WHERE lease_id = 'g4'")
    reject("stop latch", "UPDATE leases SET state = 'STARTING' WHERE lease_id = 'g4'")
    reject("stop latch", "UPDATE leases SET stop_requested_wall_s = NULL WHERE lease_id = 'g4'")

    # What the lease reserved and when it must end never change. A lower rate passes each other
    # rule, so only the identity rule can refuse it.
    for change in (
        "rate_max_mcu_h = rate_max_mcu_h - 1",
        "deadline_wall_s = 1",
        "deadline_monotonic_ns = 1",
        "quarantined = 1",
        "sleep_policy = 'KEEP_RUNNING'",
    ):
        reject("immutable", f"UPDATE leases SET {change} WHERE lease_id = 'g4'")

    # Only an accepted create that then fails can show that the provider had no capacity.
    conn.execute(
        "INSERT INTO provider_operations(lease_id, op_kind, request_id, runtime_id, state, "
        "created_wall_s, updated_wall_s) VALUES ('g4', 'CREATE', 'r2', 'rt2', 'INTENT', 1, 1)"
    )
    on_r2 = "UPDATE provider_operations SET {} WHERE request_id = 'r2'"
    conn.execute(on_r2.format("state = 'SENT'"))
    reject("capacity failure", on_r2.format("state = 'FAILED', no_capacity = 1"))
    conn.execute(on_r2.format("state = 'ACCEPTED'"))
    # The create is still accepted, so nothing says that it failed.
    reject("capacity failure", on_r2.format("no_capacity = 1"))
    conn.execute(on_r2.format("state = 'FAILED', no_capacity = 1"))
    reject("permanent", on_r2.format("no_capacity = 0"))

    reject("DELETE forbidden", "DELETE FROM leases")
    reject("DELETE forbidden", "DELETE FROM provider_operations")
    assert conn.execute("PRAGMA foreign_key_check").fetchall() == []
    return checks


def run_parity_suite() -> dict[str, int]:
    conn = open_strict_memory_db()
    states = all_raw_states()
    assert len(states) == 96

    exhaustive_checked = 0
    valid_non_identity_checked = 0

    for i, src in enumerate(states):
        aid = f"art-{i}"
        py_src_valid = src.is_valid()
        try:
            conn.execute(
                "INSERT INTO artifacts(artifact_id, data_tier, provenance_bits, sink, created_wall_s) "
                "VALUES (?, ?, ?, 'LOCAL_M3', 1797000000)",
                (aid, int(src.tier), int(src.provenance)),
            )
            sql_src_valid = True
        except sqlite3.IntegrityError:
            sql_src_valid = False
        assert sql_src_valid == py_src_valid, f"insert parity failed for {src}"

        for dst in states:
            exhaustive_checked += 1
            py_ok = validate_transition(src, dst)
            if not py_src_valid:
                assert not py_ok
                continue
            if dst.is_valid() and src != dst:
                valid_non_identity_checked += 1
            conn.execute("SAVEPOINT sp;")
            try:
                conn.execute(
                    "UPDATE artifacts SET data_tier = ?, provenance_bits = ? WHERE artifact_id = ?",
                    (int(dst.tier), int(dst.provenance), aid),
                )
                sql_ok = True
            except sqlite3.IntegrityError:
                sql_ok = False
            finally:
                conn.execute("ROLLBACK TO sp;")
                conn.execute("RELEASE sp;")
            assert sql_ok == py_ok, f"update parity failed: {src} -> {dst}"

    # Verify parent reclassification guard (Astra 6.3 Sec. 2.7)
    conn.execute(
        "INSERT INTO artifacts(artifact_id, data_tier, provenance_bits, sink, created_wall_s) "
        "VALUES ('p1', 1, 0, 'COLAB', 1797000000)"
    )
    conn.execute(
        "INSERT INTO artifacts(artifact_id, data_tier, provenance_bits, sink, created_wall_s) "
        "VALUES ('c1', 1, 1, 'OPEN_WEIGHTS', 1797000001)"
    )
    conn.execute(
        "INSERT INTO artifact_lineage(parent_id, child_id, created_wall_s) VALUES ('p1', 'c1', 1797000002)"
    )
    refused(
        conn,
        "art_no_launder",
        "UPDATE artifacts SET provenance_bits = 2 WHERE artifact_id = 'p1'",
    )

    # Verify P0-1 exact integer ceiling arithmetic in SQLite
    ceil_ok = conn.execute("SELECT (12880 * (1 + 5400) + 3599) / 3600").fetchone()[0]
    assert ceil_ok == 19324

    assert exhaustive_checked == 9216
    assert valid_non_identity_checked == 4032
    return {
        "exhaustive_pairs": exhaustive_checked,
        "valid_non_identity_pairs": valid_non_identity_checked,
        "v6_lease_refusals": check_v6_lease_rules(),
        "migrations": len(MIGRATIONS),
        "sqlite_version": conn.execute("SELECT sqlite_version()").fetchone()[0],
    }


if __name__ == "__main__":
    summary = run_parity_suite()
    print(f"PARITY OK: {summary}")
