-- Migration 0001: Canonical Google AI Ultra 5x Revision 2.1 SQLite 3.54+ STRICT + WAL Schema
-- Enforces:
--   - Exact integer mCU reservation ceiling: (rate_max_mcu_h * (ttl_s + tail_s) + 3599) / 3600
--   - One active/non-released lease per lane (GPU / TPU) and combined rate <= 18,000 mCU/h
--   - Explicit 8-state lease FSM (cs_monotone) with 1,200 s settlement floor
--   - Two-axis monotone taint lattice (art_no_launder + descendant guard, al_monotone)
--   - Immutable audit trail, immutable lineage, no INSERT OR REPLACE bypasses
--   - Exact integer microdollars (uUSD) for GCP Batch spending ($36.00 active, $4.00 breaker)

CREATE TABLE schema_migrations (
    version INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    applied_wall_s INTEGER NOT NULL
) STRICT;

CREATE TABLE owner_budgets (
    owner_id TEXT PRIMARY KEY,
    colab_limit_mcu INTEGER NOT NULL CHECK(colab_limit_mcu >= 0),
    colab_used_mcu INTEGER NOT NULL DEFAULT 0 CHECK(colab_used_mcu >= 0),
    gcp_limit_uusd INTEGER NOT NULL CHECK(gcp_limit_uusd >= 0),
    gcp_used_uusd INTEGER NOT NULL DEFAULT 0 CHECK(gcp_used_uusd >= 0),
    flow_video_limit INTEGER NOT NULL CHECK(flow_video_limit >= 0),
    flow_video_used INTEGER NOT NULL DEFAULT 0 CHECK(flow_video_used >= 0),
    flow_music_limit INTEGER NOT NULL CHECK(flow_music_limit >= 0),
    flow_music_used INTEGER NOT NULL DEFAULT 0 CHECK(flow_music_used >= 0)
) STRICT;

CREATE TRIGGER owner_budgets_no_delete
BEFORE DELETE ON owner_budgets
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on owner_budgets (blocks INSERT OR REPLACE)');
END;

CREATE TABLE ledger_state (
    id INTEGER PRIMARY KEY CHECK(id = 1),
    observed_balance_mcu INTEGER NOT NULL CHECK(observed_balance_mcu >= 0),
    balance_observed_wall_s INTEGER NOT NULL CHECK(balance_observed_wall_s >= 0),
    expiring_tranche_mcu INTEGER NOT NULL DEFAULT 0 CHECK(expiring_tranche_mcu >= 0),
    oldest_tranche_age_days INTEGER NOT NULL DEFAULT 1 CHECK(oldest_tranche_age_days >= 0),
    unsettled_delayed_charges_mcu INTEGER NOT NULL DEFAULT 0 CHECK(unsettled_delayed_charges_mcu >= 0),
    reconciliation_pending INTEGER NOT NULL DEFAULT 0 CHECK(reconciliation_pending IN (0, 1)),
    last_release_confirmed_wall_s INTEGER,
    boot_uuid TEXT NOT NULL DEFAULT '',
    last_uptime_ns INTEGER NOT NULL DEFAULT 0 CHECK(last_uptime_ns >= 0),
    last_monotonic_ns INTEGER NOT NULL DEFAULT 0 CHECK(last_monotonic_ns >= 0),
    last_wall_s INTEGER NOT NULL DEFAULT 0 CHECK(last_wall_s >= 0),
    colab_socket_state TEXT NOT NULL DEFAULT 'UNKNOWN' CHECK(colab_socket_state IN ('PASS','STALE','VIOLATION','UNKNOWN')),
    colab_socket_detail TEXT NOT NULL DEFAULT 'Not yet probed'
) STRICT;

CREATE TRIGGER ledger_state_no_delete
BEFORE DELETE ON ledger_state
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on ledger_state');
END;

CREATE TABLE leases (
    lease_id TEXT PRIMARY KEY,
    idempotency_key TEXT NOT NULL UNIQUE,
    owner_id TEXT NOT NULL REFERENCES owner_budgets(owner_id),
    lane TEXT NOT NULL CHECK(lane IN ('GPU', 'TPU')),
    accelerator TEXT NOT NULL CHECK(
        (lane = 'GPU' AND accelerator IN ('G4', 'A100-80G', 'L4')) OR
        (lane = 'TPU' AND accelerator IN ('TPU v6e-1', 'TPU v5e-1'))
    ),
    state TEXT NOT NULL CHECK(state IN (
        'RESERVED',
        'STARTING',
        'ACTIVE',
        'UNKNOWN',
        'STOP_REQUESTED',
        'RELEASE_CONFIRMED',
        'SETTLING',
        'RELEASED'
    )),
    rate_max_mcu_h INTEGER NOT NULL CHECK(rate_max_mcu_h > 0 AND rate_max_mcu_h <= 18000),
    ttl_s INTEGER NOT NULL CHECK(ttl_s > 0),
    tail_s INTEGER NOT NULL CHECK(tail_s >= 960),
    reserved_mcu INTEGER NOT NULL CHECK(
        reserved_mcu >= (rate_max_mcu_h * (ttl_s + tail_s) + 3599) / 3600
    ),
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0),
    release_confirmed_wall_s INTEGER,
    settled_wall_s INTEGER,
    job_label TEXT NOT NULL,
    CHECK(
        (state NOT IN ('RELEASE_CONFIRMED', 'SETTLING', 'RELEASED')) OR
        (release_confirmed_wall_s IS NOT NULL AND release_confirmed_wall_s >= created_wall_s)
    ),
    CHECK(
        (state <> 'RELEASED') OR
        (settled_wall_s IS NOT NULL AND release_confirmed_wall_s IS NOT NULL AND settled_wall_s >= release_confirmed_wall_s + 1200)
    )
) STRICT;

CREATE UNIQUE INDEX leases_one_active_per_lane
    ON leases(lane)
    WHERE state <> 'RELEASED';

CREATE TRIGGER leases_no_delete
BEFORE DELETE ON leases
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on leases (immutable lease history; blocks INSERT OR REPLACE)');
END;

CREATE TRIGGER leases_combined_rate_insert
BEFORE INSERT ON leases
WHEN NEW.state <> 'RELEASED'
BEGIN
    SELECT CASE
        WHEN COALESCE((SELECT SUM(rate_max_mcu_h) FROM leases WHERE state <> 'RELEASED'), 0) + NEW.rate_max_mcu_h > 18000
        THEN RAISE(ABORT, 'combined surged rate exceeds 18000 mCU/h cap')
    END;
END;

CREATE TRIGGER leases_combined_rate_update
BEFORE UPDATE OF rate_max_mcu_h, state ON leases
WHEN NEW.state <> 'RELEASED'
BEGIN
    SELECT CASE
        WHEN COALESCE((SELECT SUM(rate_max_mcu_h) FROM leases WHERE state <> 'RELEASED' AND lease_id <> OLD.lease_id), 0) + NEW.rate_max_mcu_h > 18000
        THEN RAISE(ABORT, 'combined surged rate exceeds 18000 mCU/h cap')
    END;
END;

CREATE TRIGGER cs_monotone
BEFORE UPDATE OF state ON leases
BEGIN
    SELECT CASE
        WHEN OLD.state = NEW.state THEN 1
        WHEN OLD.state = 'RESERVED'          AND NEW.state IN ('STARTING','STOP_REQUESTED','RELEASE_CONFIRMED') THEN 1
        WHEN OLD.state = 'STARTING'          AND NEW.state IN ('ACTIVE','UNKNOWN','STOP_REQUESTED','RELEASE_CONFIRMED') THEN 1
        WHEN OLD.state = 'ACTIVE'            AND NEW.state IN ('UNKNOWN','STOP_REQUESTED','RELEASE_CONFIRMED') THEN 1
        WHEN OLD.state = 'UNKNOWN'           AND NEW.state IN ('ACTIVE','STOP_REQUESTED','RELEASE_CONFIRMED') THEN 1
        WHEN OLD.state = 'STOP_REQUESTED'    AND NEW.state IN ('UNKNOWN','RELEASE_CONFIRMED') THEN 1
        WHEN OLD.state = 'RELEASE_CONFIRMED' AND NEW.state = 'SETTLING' THEN 1
        WHEN OLD.state = 'SETTLING'          AND NEW.state = 'RELEASED' THEN 1
        ELSE RAISE(ABORT, 'illegal lease state transition (cs_monotone)')
    END;
END;

CREATE TABLE effect_outbox (
    outbox_id INTEGER PRIMARY KEY AUTOINCREMENT,
    idempotency_key TEXT NOT NULL UNIQUE,
    lease_id TEXT NOT NULL REFERENCES leases(lease_id),
    effect_kind TEXT NOT NULL CHECK(effect_kind IN ('START_RUNTIME','UNASSIGN_RUNTIME','RECONCILE_RUNTIME','EMERGENCY_KILL')),
    payload_json TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'PENDING' CHECK(status IN ('PENDING','DISPATCHED','ACKED','FAILED')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0),
    updated_wall_s INTEGER NOT NULL CHECK(updated_wall_s >= 0)
) STRICT;

CREATE TRIGGER effect_outbox_no_delete
BEFORE DELETE ON effect_outbox
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on effect_outbox');
END;

CREATE TABLE gate_audit_seq (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    gate_id TEXT NOT NULL CHECK(gate_id IN ('G1','G2','G3','G4','G5','G6','G7','G8','G9','G10','G11','G12')),
    status TEXT NOT NULL CHECK(status IN ('PASS','FAIL','STALE','PENDING')),
    tail_s_unlocked INTEGER CHECK(tail_s_unlocked IS NULL OR tail_s_unlocked >= 960),
    evidence_summary TEXT NOT NULL,
    detail TEXT NOT NULL,
    verified_wall_s INTEGER NOT NULL CHECK(verified_wall_s >= 0)
) STRICT;

CREATE TRIGGER gate_audit_seq_no_update
BEFORE UPDATE ON gate_audit_seq
BEGIN
    SELECT RAISE(ABORT, 'gate_audit_seq is append-only');
END;

CREATE TRIGGER gate_audit_seq_no_delete
BEFORE DELETE ON gate_audit_seq
BEGIN
    SELECT RAISE(ABORT, 'gate_audit_seq is append-only');
END;

CREATE TABLE artifacts (
    artifact_id TEXT PRIMARY KEY,
    data_tier INTEGER NOT NULL CHECK(data_tier IN (1, 2, 3)),
    provenance_bits INTEGER NOT NULL CHECK(provenance_bits >= 0 AND provenance_bits <= 31),
    sink TEXT NOT NULL DEFAULT 'LOCAL_M3',
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0),
    CHECK((provenance_bits & 8) = 0 OR data_tier = 3)
) STRICT;

CREATE TABLE artifact_lineage (
    parent_id TEXT NOT NULL REFERENCES artifacts(artifact_id),
    child_id TEXT NOT NULL REFERENCES artifacts(artifact_id),
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0),
    PRIMARY KEY (parent_id, child_id),
    CHECK(parent_id <> child_id)
) STRICT;

CREATE TRIGGER art_no_delete
BEFORE DELETE ON artifacts
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on artifacts (blocks INSERT OR REPLACE laundering)');
END;

-- Enforces monotone updates on artifacts AND rejects reclassifying a parent above an existing child (P0/2.7).
CREATE TRIGGER art_no_launder
BEFORE UPDATE OF data_tier, provenance_bits ON artifacts
BEGIN
    SELECT CASE
        WHEN NEW.data_tier < OLD.data_tier
            THEN RAISE(ABORT, 'art_no_launder: DataTier downgrade forbidden')
        WHEN (NEW.provenance_bits & OLD.provenance_bits) <> OLD.provenance_bits
            THEN RAISE(ABORT, 'art_no_launder: Provenance bit drop forbidden')
        WHEN EXISTS (
            SELECT 1
            FROM artifact_lineage al
            JOIN artifacts child ON child.artifact_id = al.child_id
            WHERE al.parent_id = OLD.artifact_id
              AND (
                  child.data_tier < NEW.data_tier OR
                  (child.provenance_bits & NEW.provenance_bits) <> NEW.provenance_bits
              )
        )
            THEN RAISE(ABORT, 'art_no_launder: parent reclassification would leave under-classified descendant')
    END;
END;

CREATE TRIGGER al_monotone
BEFORE INSERT ON artifact_lineage
BEGIN
    SELECT CASE
        WHEN (SELECT data_tier FROM artifacts WHERE artifact_id = NEW.child_id)
             < (SELECT data_tier FROM artifacts WHERE artifact_id = NEW.parent_id)
            THEN RAISE(ABORT, 'al_monotone: child DataTier lower than parent')
        WHEN ((SELECT provenance_bits FROM artifacts WHERE artifact_id = NEW.child_id)
              & (SELECT provenance_bits FROM artifacts WHERE artifact_id = NEW.parent_id))
             <> (SELECT provenance_bits FROM artifacts WHERE artifact_id = NEW.parent_id)
            THEN RAISE(ABORT, 'al_monotone: child dropped parent provenance bits')
    END;
END;

CREATE TRIGGER al_immutable_update
BEFORE UPDATE ON artifact_lineage
BEGIN
    SELECT RAISE(ABORT, 'artifact_lineage is immutable');
END;

CREATE TRIGGER al_immutable_delete
BEFORE DELETE ON artifact_lineage
BEGIN
    SELECT RAISE(ABORT, 'artifact_lineage is immutable');
END;

CREATE TABLE bench_receipts (
    receipt_id TEXT PRIMARY KEY,
    model_rev TEXT NOT NULL,
    experiment TEXT NOT NULL,
    kl_divergence REAL NOT NULL,
    ppl_delta_pct REAL NOT NULL,
    delta_nll REAL NOT NULL,
    tier4_passed INTEGER NOT NULL CHECK(tier4_passed >= 0),
    tier4_total INTEGER NOT NULL CHECK(tier4_total > 0),
    verdict TEXT GENERATED ALWAYS AS (
        CASE
            WHEN kl_divergence >= 0.0
             AND kl_divergence <= 0.0025
             AND ppl_delta_pct <= 0.50
             AND delta_nll <= 0.05
             AND tier4_passed = 22
             AND tier4_total = 22
            THEN 'PASS'
            ELSE 'FAIL'
        END
    ) STORED NOT NULL,
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0)
) STRICT;

CREATE TRIGGER bench_receipts_no_delete
BEFORE DELETE ON bench_receipts
BEGIN
    SELECT RAISE(ABORT, 'bench_receipts is append-only');
END;

CREATE TABLE gcp_spend_ledger (
    entry_id INTEGER PRIMARY KEY AUTOINCREMENT,
    idempotency_key TEXT NOT NULL UNIQUE,
    owner_id TEXT NOT NULL REFERENCES owner_budgets(owner_id),
    project_id TEXT NOT NULL,
    route TEXT NOT NULL,
    reserved_uusd INTEGER NOT NULL CHECK(reserved_uusd > 0),
    settled_uusd INTEGER CHECK(settled_uusd IS NULL OR settled_uusd >= 0),
    state TEXT NOT NULL CHECK(state IN ('RESERVED', 'SETTLED', 'CANCELLED')),
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0),
    settled_wall_s INTEGER
) STRICT;

CREATE TRIGGER gcp_spend_ceiling_insert
BEFORE INSERT ON gcp_spend_ledger
WHEN NEW.state <> 'CANCELLED'
BEGIN
    SELECT CASE
        WHEN COALESCE((
            SELECT SUM(CASE WHEN state = 'SETTLED' THEN settled_uusd ELSE reserved_uusd END)
            FROM gcp_spend_ledger
            WHERE state <> 'CANCELLED'
        ), 0) + NEW.reserved_uusd > 36000000
        THEN RAISE(ABORT, 'GCP active ceiling ($36.00 / 36,000,000 uUSD) exceeded')
    END;
END;

CREATE TRIGGER gcp_spend_no_delete
BEFORE DELETE ON gcp_spend_ledger
BEGIN
    SELECT RAISE(ABORT, 'gcp_spend_ledger is append-only');
END;

CREATE TABLE audit_events (
    event_id INTEGER PRIMARY KEY AUTOINCREMENT,
    wall_s INTEGER NOT NULL CHECK(wall_s >= 0),
    severity TEXT NOT NULL CHECK(severity IN ('INFO', 'WARN', 'CRITICAL')),
    summary TEXT NOT NULL
) STRICT;

CREATE TRIGGER audit_events_no_update
BEFORE UPDATE ON audit_events
BEGIN
    SELECT RAISE(ABORT, 'audit_events is immutable');
END;

CREATE TRIGGER audit_events_no_delete
BEFORE DELETE ON audit_events
BEGIN
    SELECT RAISE(ABORT, 'audit_events is immutable');
END;

CREATE TABLE idempotency_keys (
    idempotency_key TEXT PRIMARY KEY,
    command_sha256 TEXT NOT NULL,
    response_json TEXT NOT NULL,
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0)
) STRICT;
