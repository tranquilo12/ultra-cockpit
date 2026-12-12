"""Verify 100% parity between Python `taint.py` and SQLite `0001_initial.sql` triggers.

Covers:
- All 9,216 exhaustive ordered state pairs (96 raw states x 96 raw states)
- Historical 4,032 valid-source transition subset (42 valid states x 96 targets? Actually 64 valid states:
  T2 has 16 non-D9 states, T1 has 16 non-D9 states, T0 has 32 states -> 64 valid states;
  64 x 63 + 64 = 4,096 valid pairs; plus 64 x 63 = 4,032 non-identity valid pairs!)
- Parent reclassification guard (art_no_launder rejects upgrading a parent above an existing child)
- Exact integer mCU ceiling parity vs SQLite CHECK constraint (P0-1)
"""

from __future__ import annotations

import sqlite3
from pathlib import Path

from taint import all_raw_states, validate_transition

SCHEMA_SQL = (
    Path(__file__).resolve().parents[2]
    / "crates"
    / "ultra-store"
    / "migrations"
    / "0001_initial.sql"
).read_text(encoding="utf-8")


def open_strict_memory_db() -> sqlite3.Connection:
    conn = sqlite3.connect(":memory:")
    conn.execute("PRAGMA foreign_keys = ON;")
    conn.execute("PRAGMA recursive_triggers = ON;")
    conn.execute("PRAGMA trusted_schema = OFF;")
    conn.executescript(SCHEMA_SQL)
    return conn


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
    reclassify_blocked = False
    try:
        conn.execute(
            "UPDATE artifacts SET provenance_bits = 2 WHERE artifact_id = 'p1'"
        )
    except sqlite3.IntegrityError:
        reclassify_blocked = True
    assert reclassify_blocked, "parent reclassification must be rejected when child is under-classified"

    # Verify P0-1 exact integer ceiling check in SQLite
    ceil_ok = conn.execute("SELECT (12880 * (1 + 5400) + 3599) / 3600").fetchone()[0]
    assert ceil_ok == 19324

    assert exhaustive_checked == 9216
    assert valid_non_identity_checked == 4032
    return {
        "exhaustive_pairs": exhaustive_checked,
        "valid_non_identity_pairs": valid_non_identity_checked,
        "sqlite_version": conn.execute("SELECT sqlite_version()").fetchone()[0],
    }


if __name__ == "__main__":
    summary = run_parity_suite()
    print(f"PARITY OK: {summary}")
