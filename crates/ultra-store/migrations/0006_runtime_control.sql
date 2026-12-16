-- Migration 0006: Release 2.0 runtime control ledger.
--   - Persistent ledger kind and cap scope
--   - Hardware catalogue, one-time approvals, provider operations, runtimes, connections
--   - Monthly settlement, owner usage and unattributed use
--   - Joint rebuild of `leases` and `effect_outbox` with legacy quarantine
--   - Decision D6 (Option 6A): one lane and rate cap over all accounts together
--   - Permanent stop latch and anti-bypass rule for `VOIDED`
--
-- The migration runner applies this file in one transaction with `foreign_keys = ON`.

ALTER TABLE ledger_state ADD COLUMN ledger_kind TEXT NOT NULL DEFAULT 'production'
    CHECK(ledger_kind IN ('production', 'simulation'));
ALTER TABLE ledger_state ADD COLUMN cap_scope TEXT NOT NULL DEFAULT 'GLOBAL'
    CHECK(cap_scope IN ('GLOBAL', 'PER_VERIFIED_SUBJECT'));
-- Counts each confirmed removal. A provider answer carries the count from before its request,
-- so an answer that is older than a removal is known without the wall clock.
ALTER TABLE ledger_state ADD COLUMN removal_seq INTEGER NOT NULL DEFAULT 0
    CHECK(removal_seq >= 0);

-- The ledger kind selects the simulation-only write paths, so it never changes.
CREATE TRIGGER ledger_state_kind_immutable
BEFORE UPDATE OF ledger_kind ON ledger_state
WHEN NEW.ledger_kind <> OLD.ledger_kind
BEGIN
    SELECT RAISE(ABORT, 'ledger_kind is permanent');
END;

CREATE TABLE hardware_catalog (
    hardware_key TEXT PRIMARY KEY,
    variant TEXT NOT NULL,
    accelerator TEXT NOT NULL,
    shape TEXT NOT NULL,
    lane TEXT CHECK(lane IS NULL OR lane IN ('GPU', 'TPU')),
    eligible INTEGER NOT NULL DEFAULT 0 CHECK(eligible IN (0, 1)),
    allocatable INTEGER NOT NULL DEFAULT 0 CHECK(allocatable IN (0, 1)),
    calibrated_rate_mcu_h INTEGER CHECK(calibrated_rate_mcu_h IS NULL OR calibrated_rate_mcu_h > 0),
    observed_vram_mb INTEGER CHECK(observed_vram_mb IS NULL OR observed_vram_mb >= 0),
    rate_observed_wall_s INTEGER,
    updated_wall_s INTEGER NOT NULL CHECK(updated_wall_s >= 0),
    CHECK(
        allocatable = 0 OR (
            eligible = 1
            AND lane IS NOT NULL
            AND calibrated_rate_mcu_h IS NOT NULL
            AND calibrated_rate_mcu_h > 0
            AND rate_observed_wall_s IS NOT NULL
        )
    )
) STRICT;

CREATE TRIGGER hardware_catalog_no_delete
BEFORE DELETE ON hardware_catalog
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on hardware_catalog');
END;

-- What each Google account of each profile can start. `hardware_catalog` holds what the
-- hardware is; this table holds who can use it.
CREATE TABLE account_hardware_eligibility (
    profile_id TEXT NOT NULL REFERENCES accounts(profile_id),
    verified_subject_id TEXT NOT NULL CHECK(length(verified_subject_id) = 64),
    hardware_key TEXT NOT NULL REFERENCES hardware_catalog(hardware_key),
    eligible INTEGER NOT NULL CHECK(eligible IN (0, 1)),
    updated_wall_s INTEGER NOT NULL CHECK(updated_wall_s >= 0),
    PRIMARY KEY (profile_id, verified_subject_id, hardware_key)
) STRICT;

CREATE TRIGGER account_hardware_eligibility_no_delete
BEFORE DELETE ON account_hardware_eligibility
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on account_hardware_eligibility');
END;

CREATE TABLE approvals (
    approval_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK(kind IN ('RUNTIME', 'CALIBRATION')),
    profile_id TEXT NOT NULL REFERENCES accounts(profile_id),
    verified_subject_id TEXT NOT NULL CHECK(length(verified_subject_id) = 64),
    owner_id TEXT NOT NULL REFERENCES owner_budgets(owner_id),
    hardware_key TEXT NOT NULL CHECK(length(hardware_key) >= 5 AND hardware_key LIKE '%/%/%'),
    workload_profile TEXT NOT NULL,
    sleep_policy TEXT NOT NULL CHECK(sleep_policy IN ('STOP_ON_SLEEP', 'KEEP_RUNNING')),
    diagnostic_sha256 TEXT,
    max_ttl_s INTEGER NOT NULL CHECK(max_ttl_s > 0),
    max_reservation_mcu INTEGER NOT NULL CHECK(max_reservation_mcu > 0),
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0),
    expires_wall_s INTEGER NOT NULL CHECK(expires_wall_s >= 0),
    consumed_by_lease_id TEXT,
    consumed_wall_s INTEGER,
    revoked_wall_s INTEGER,
    human_auth_nonce TEXT NOT NULL UNIQUE,
    canonical_request_sha256 TEXT NOT NULL
) STRICT;

CREATE TRIGGER approvals_no_delete
BEFORE DELETE ON approvals
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on approvals');
END;

-- What the person approved never changes, and an approval is used or revoked only one time.
CREATE TRIGGER approvals_immutable
BEFORE UPDATE ON approvals
BEGIN
    SELECT CASE
        WHEN NEW.approval_id IS NOT OLD.approval_id
          OR NEW.kind IS NOT OLD.kind
          OR NEW.profile_id IS NOT OLD.profile_id
          OR NEW.verified_subject_id IS NOT OLD.verified_subject_id
          OR NEW.owner_id IS NOT OLD.owner_id
          OR NEW.hardware_key IS NOT OLD.hardware_key
          OR NEW.workload_profile IS NOT OLD.workload_profile
          OR NEW.sleep_policy IS NOT OLD.sleep_policy
          OR NEW.diagnostic_sha256 IS NOT OLD.diagnostic_sha256
          OR NEW.max_ttl_s IS NOT OLD.max_ttl_s
          OR NEW.max_reservation_mcu IS NOT OLD.max_reservation_mcu
          OR NEW.created_wall_s IS NOT OLD.created_wall_s
          OR NEW.expires_wall_s IS NOT OLD.expires_wall_s
          OR NEW.human_auth_nonce IS NOT OLD.human_auth_nonce
          OR NEW.canonical_request_sha256 IS NOT OLD.canonical_request_sha256
            THEN RAISE(ABORT, 'approval bindings are immutable')
        WHEN OLD.consumed_by_lease_id IS NOT NULL OR OLD.revoked_wall_s IS NOT NULL
            THEN RAISE(ABORT, 'approval is already consumed or revoked')
    END;
END;

-- ---------------------------------------------------------------------------
-- Joint rebuild of `leases` and `effect_outbox`.
-- Create and copy both new tables, drop both old tables, then rename. No trigger that
-- names these tables may exist before the renames are complete.
-- ---------------------------------------------------------------------------

CREATE TABLE leases_v6 (
    lease_id TEXT PRIMARY KEY,
    idempotency_key TEXT NOT NULL UNIQUE,
    owner_id TEXT NOT NULL REFERENCES owner_budgets(owner_id),
    lane TEXT NOT NULL CHECK(lane IN ('GPU', 'TPU')),
    accelerator TEXT NOT NULL CHECK(length(accelerator) >= 1 AND length(accelerator) <= 64),
    state TEXT NOT NULL CHECK(state IN (
        'RESERVED',
        'STARTING',
        'ACTIVE',
        'UNKNOWN',
        'STOP_REQUESTED',
        'RELEASE_CONFIRMED',
        'SETTLING',
        'RELEASED',
        'VOIDED'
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
    profile_id TEXT NOT NULL DEFAULT 'per',
    verified_subject_id TEXT CHECK(verified_subject_id IS NULL OR length(verified_subject_id) = 64),
    hardware_key TEXT NOT NULL CHECK(length(hardware_key) >= 5 AND hardware_key LIKE '%/%/%'),
    workload_profile TEXT NOT NULL DEFAULT 'INTERACTIVE_COMPUTE' CHECK(workload_profile IN (
        'INTERACTIVE_COMPUTE',
        'SUPERVISED_EXECUTION',
        'UNATTENDED_EXECUTION',
        'EXTERNAL_STORAGE',
        'AGENT_EXECUTION',
        'CALIBRATION'
    )),
    sleep_policy TEXT NOT NULL DEFAULT 'STOP_ON_SLEEP'
        CHECK(sleep_policy IN ('STOP_ON_SLEEP', 'KEEP_RUNNING')),
    deadline_wall_s INTEGER,
    deadline_monotonic_ns INTEGER CHECK(deadline_monotonic_ns IS NULL OR deadline_monotonic_ns >= 0),
    stop_requested_wall_s INTEGER,
    approval_id TEXT REFERENCES approvals(approval_id),
    runtime_id TEXT,
    image_version TEXT,
    quarantined INTEGER NOT NULL DEFAULT 0 CHECK(quarantined IN (0, 1)),
    -- `ledger_state.removal_seq` of the last confirmed removal of this lease.
    last_removal_seq INTEGER NOT NULL DEFAULT 0 CHECK(last_removal_seq >= 0),
    -- Set while the runtime shows another image than the one that passed G4. It needs a new G4.
    image_changed_wall_s INTEGER,
    -- Set from a sleep or reboot until the runtime is in use again.
    sleep_reconcile_wall_s INTEGER,
    -- The lane and the hardware name the same kind of device. `substr` and not `LIKE`: `LIKE`
    -- reads `_` as a wildcard and ignores case.
    CHECK(
        (lane = 'GPU' AND substr(hardware_key, 1, 12) = 'VARIANT_GPU/') OR
        (lane = 'TPU' AND substr(hardware_key, 1, 12) = 'VARIANT_TPU/')
    ),
    CHECK(
        (state NOT IN ('RELEASE_CONFIRMED', 'SETTLING', 'RELEASED')) OR
        (release_confirmed_wall_s IS NOT NULL AND release_confirmed_wall_s >= created_wall_s)
    ),
    CHECK(
        (state <> 'RELEASED') OR
        (settled_wall_s IS NOT NULL AND release_confirmed_wall_s IS NOT NULL AND settled_wall_s >= release_confirmed_wall_s + 1200)
    ),
    CHECK(
        quarantined = 1
        OR state IN ('RELEASED', 'VOIDED')
        OR (verified_subject_id IS NOT NULL AND length(verified_subject_id) = 64)
    )
) STRICT;

-- A v5 row has no verified subject, runtime ID or approval, so each open v5 lease is
-- quarantined. A recorded stop request keeps its latch over the upgrade.
INSERT INTO leases_v6 (
    lease_id, idempotency_key, owner_id, lane, accelerator, state, rate_max_mcu_h, ttl_s,
    tail_s, reserved_mcu, created_wall_s, release_confirmed_wall_s, settled_wall_s,
    job_label, profile_id, hardware_key, stop_requested_wall_s, quarantined
)
SELECT
    l.lease_id, l.idempotency_key, l.owner_id, l.lane, l.accelerator, l.state,
    l.rate_max_mcu_h, l.ttl_s, l.tail_s, l.reserved_mcu, l.created_wall_s,
    l.release_confirmed_wall_s, l.settled_wall_s, l.job_label, l.profile_id,
    CASE l.accelerator
        WHEN 'G4' THEN 'VARIANT_GPU/G4/SHAPE_STANDARD'
        WHEN 'A100-80G' THEN 'VARIANT_GPU/A100/SHAPE_STANDARD'
        WHEN 'L4' THEN 'VARIANT_GPU/L4/SHAPE_STANDARD'
        WHEN 'TPU v6e-1' THEN 'VARIANT_TPU/V6E1/SHAPE_STANDARD'
        WHEN 'TPU v5e-1' THEN 'VARIANT_TPU/V5E1/SHAPE_STANDARD'
    END,
    COALESCE(
        (SELECT MIN(o.created_wall_s) FROM effect_outbox o
          WHERE o.lease_id = l.lease_id
            AND o.effect_kind IN ('UNASSIGN_RUNTIME', 'EMERGENCY_KILL')),
        CASE WHEN l.state = 'STOP_REQUESTED' THEN l.created_wall_s END
    ),
    CASE WHEN l.state IN ('RELEASED', 'VOIDED') THEN 0 ELSE 1 END
FROM leases AS l;

CREATE TABLE effect_outbox_v6 (
    outbox_id INTEGER PRIMARY KEY AUTOINCREMENT,
    idempotency_key TEXT NOT NULL UNIQUE,
    lease_id TEXT NOT NULL REFERENCES leases_v6(lease_id),
    effect_kind TEXT NOT NULL CHECK(effect_kind IN (
        'START_RUNTIME',
        'UNASSIGN_RUNTIME',
        'RECONCILE_RUNTIME',
        'EMERGENCY_KILL',
        'STOP_RUNTIME'
    )),
    payload_json TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'PENDING' CHECK(status IN ('PENDING','DISPATCHED','ACKED','FAILED')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0),
    updated_wall_s INTEGER NOT NULL CHECK(updated_wall_s >= 0)
) STRICT;

INSERT INTO effect_outbox_v6 (
    outbox_id, idempotency_key, lease_id, effect_kind, payload_json, status, attempts,
    created_wall_s, updated_wall_s
)
SELECT
    outbox_id, idempotency_key, lease_id, effect_kind, payload_json, status, attempts,
    created_wall_s, updated_wall_s
FROM effect_outbox;

DROP TRIGGER effect_outbox_no_delete;
DROP TABLE effect_outbox;

DROP TRIGGER leases_no_delete;
DROP TRIGGER leases_combined_rate_insert;
DROP TRIGGER leases_combined_rate_update;
DROP TRIGGER cs_monotone;
DROP TRIGGER leases_account_fk_insert;
DROP TRIGGER leases_account_fk_update;
DROP INDEX leases_one_active_per_account_lane;
DROP TABLE leases;

ALTER TABLE leases_v6 RENAME TO leases;
ALTER TABLE effect_outbox_v6 RENAME TO effect_outbox;

CREATE INDEX idx_outbox_active
    ON effect_outbox(outbox_id ASC)
    WHERE status IN ('PENDING', 'DISPATCHED', 'FAILED');

CREATE TRIGGER effect_outbox_no_delete
BEFORE DELETE ON effect_outbox
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on effect_outbox');
END;

-- ---------------------------------------------------------------------------
-- Remaining Release 2.0 tables.
-- ---------------------------------------------------------------------------

CREATE TABLE provider_operations (
    op_id INTEGER PRIMARY KEY AUTOINCREMENT,
    lease_id TEXT NOT NULL REFERENCES leases(lease_id),
    op_kind TEXT NOT NULL CHECK(op_kind IN ('CREATE', 'DELETE')),
    request_id TEXT NOT NULL UNIQUE,
    runtime_id TEXT NOT NULL,
    operation_name TEXT,
    state TEXT NOT NULL CHECK(state IN ('INTENT','SENT','ACCEPTED','SUCCEEDED','FAILED','AMBIGUOUS')),
    definite_non_creating_refusal INTEGER NOT NULL DEFAULT 0
        CHECK(definite_non_creating_refusal IN (0, 1)),
    -- The accepted create operation ended without capacity, so it made nothing.
    no_capacity INTEGER NOT NULL DEFAULT 0 CHECK(no_capacity IN (0, 1)),
    http_status INTEGER,
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0),
    updated_wall_s INTEGER NOT NULL CHECK(updated_wall_s >= 0),
    CHECK(definite_non_creating_refusal = 0 OR (op_kind = 'CREATE' AND state = 'FAILED')),
    CHECK(no_capacity = 0 OR (op_kind = 'CREATE' AND state = 'FAILED'))
) STRICT;

CREATE UNIQUE INDEX provider_operations_one_create_per_runtime
    ON provider_operations(runtime_id)
    WHERE op_kind = 'CREATE';

CREATE INDEX idx_provider_operations_lease
    ON provider_operations(lease_id, op_kind);

CREATE TRIGGER provider_operations_no_delete
BEFORE DELETE ON provider_operations
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on provider_operations');
END;

-- A create can never go back to "not sent", and only the direct answer to the create request
-- can prove that nothing was created. Without these rules an UPDATE could open `VOIDED`.
CREATE TRIGGER provider_operations_monotone
BEFORE UPDATE ON provider_operations
BEGIN
    SELECT CASE
        WHEN NEW.op_id IS NOT OLD.op_id
          OR NEW.lease_id IS NOT OLD.lease_id
          OR NEW.op_kind IS NOT OLD.op_kind
          OR NEW.request_id IS NOT OLD.request_id
          OR NEW.runtime_id IS NOT OLD.runtime_id
          OR NEW.created_wall_s IS NOT OLD.created_wall_s
            THEN RAISE(ABORT, 'provider operation identity is immutable')
        WHEN NEW.state <> OLD.state AND NOT (
                (OLD.state = 'INTENT' AND NEW.state IN ('SENT','FAILED')) OR
                (OLD.state = 'SENT' AND NEW.state IN ('ACCEPTED','SUCCEEDED','FAILED','AMBIGUOUS')) OR
                (OLD.state = 'ACCEPTED' AND NEW.state IN ('SUCCEEDED','FAILED','AMBIGUOUS')) OR
                (OLD.state = 'AMBIGUOUS' AND NEW.state IN ('ACCEPTED','SUCCEEDED','FAILED'))
            )
            THEN RAISE(ABORT, 'illegal provider operation transition')
        WHEN NEW.definite_non_creating_refusal < OLD.definite_non_creating_refusal
            THEN RAISE(ABORT, 'a definite refusal is permanent')
        WHEN NEW.definite_non_creating_refusal > OLD.definite_non_creating_refusal
             AND OLD.state NOT IN ('INTENT','SENT')
            THEN RAISE(ABORT, 'a definite refusal must answer the create request directly')
        WHEN NEW.no_capacity < OLD.no_capacity
            THEN RAISE(ABORT, 'a capacity failure is permanent')
        WHEN NEW.no_capacity > OLD.no_capacity
             AND NOT (OLD.state = 'ACCEPTED' AND NEW.state = 'FAILED')
            THEN RAISE(ABORT, 'a capacity failure must end an accepted create')
    END;
END;

CREATE TABLE runtimes (
    runtime_id TEXT PRIMARY KEY,
    lease_id TEXT REFERENCES leases(lease_id),
    profile_id TEXT NOT NULL REFERENCES accounts(profile_id),
    verified_subject_id TEXT NOT NULL CHECK(length(verified_subject_id) = 64),
    provider_name TEXT NOT NULL UNIQUE,
    hardware_key TEXT NOT NULL CHECK(length(hardware_key) >= 5 AND hardware_key LIKE '%/%/%'),
    image_version TEXT,
    observed_vram_mb INTEGER,
    state TEXT NOT NULL CHECK(state IN (
        'OBSERVED_ACTIVE', 'STOPPING', 'REMOVAL_CONFIRMED', 'UNOWNED_EXTERNAL'
    )),
    first_seen_wall_s INTEGER NOT NULL CHECK(first_seen_wall_s >= 0),
    last_seen_wall_s INTEGER NOT NULL CHECK(last_seen_wall_s >= 0),
    absent_confirmations INTEGER NOT NULL DEFAULT 0 CHECK(absent_confirmations >= 0),
    last_absent_check_wall_s INTEGER,
    -- `ledger_state.removal_seq` of the last confirmed removal of this runtime.
    last_removal_seq INTEGER NOT NULL DEFAULT 0 CHECK(last_removal_seq >= 0)
) STRICT;

CREATE TRIGGER runtimes_no_delete
BEFORE DELETE ON runtimes
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on runtimes');
END;

-- Local connection data only. This table has no column for a provider proxy token.
CREATE TABLE connections (
    connection_id TEXT PRIMARY KEY,
    lease_id TEXT NOT NULL REFERENCES leases(lease_id),
    loopback_url TEXT NOT NULL,
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0),
    disconnected_wall_s INTEGER
) STRICT;

CREATE TRIGGER connections_no_delete
BEFORE DELETE ON connections
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on connections');
END;

CREATE TABLE settlements (
    settlement_id TEXT PRIMARY KEY,
    lease_id TEXT NOT NULL UNIQUE REFERENCES leases(lease_id),
    profile_id TEXT NOT NULL REFERENCES accounts(profile_id),
    verified_subject_id TEXT NOT NULL CHECK(length(verified_subject_id) = 64),
    owner_id TEXT NOT NULL REFERENCES owner_budgets(owner_id),
    budget_period TEXT NOT NULL CHECK(length(budget_period) = 7),
    reserved_mcu INTEGER NOT NULL CHECK(reserved_mcu >= 0),
    estimated_mcu INTEGER NOT NULL CHECK(estimated_mcu >= 0),
    observed_delta_mcu INTEGER CHECK(observed_delta_mcu IS NULL OR observed_delta_mcu >= 0),
    settled_mcu INTEGER NOT NULL CHECK(settled_mcu >= 0),
    unresolved_mcu INTEGER NOT NULL CHECK(unresolved_mcu >= 0),
    unattributed_mcu INTEGER NOT NULL DEFAULT 0 CHECK(unattributed_mcu >= 0),
    resolution_branch TEXT NOT NULL CHECK(resolution_branch IN (
        'PRO_RATA', 'ESTIMATED_PLUS_UNATTRIBUTED', 'UNRESOLVED_HOLD'
    )),
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0),
    resolved_wall_s INTEGER
) STRICT;

CREATE INDEX idx_settlements_subject_period
    ON settlements(verified_subject_id, budget_period);

CREATE TRIGGER settlements_no_delete
BEFORE DELETE ON settlements
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on settlements');
END;

-- Only an unresolved hold can change, and its identity never changes.
CREATE TRIGGER settlements_resolved_immutable
BEFORE UPDATE ON settlements
BEGIN
    SELECT CASE
        WHEN OLD.resolved_wall_s IS NOT NULL
            THEN RAISE(ABORT, 'a resolved settlement is immutable')
        WHEN NEW.settlement_id IS NOT OLD.settlement_id
          OR NEW.lease_id IS NOT OLD.lease_id
          OR NEW.profile_id IS NOT OLD.profile_id
          OR NEW.verified_subject_id IS NOT OLD.verified_subject_id
          OR NEW.owner_id IS NOT OLD.owner_id
          OR NEW.budget_period IS NOT OLD.budget_period
          OR NEW.created_wall_s IS NOT OLD.created_wall_s
            THEN RAISE(ABORT, 'settlement identity is immutable')
    END;
END;

CREATE TABLE owner_monthly_usage (
    budget_period TEXT NOT NULL CHECK(length(budget_period) = 7),
    owner_id TEXT NOT NULL REFERENCES owner_budgets(owner_id),
    settled_mcu INTEGER NOT NULL DEFAULT 0 CHECK(settled_mcu >= 0),
    unresolved_mcu INTEGER NOT NULL DEFAULT 0 CHECK(unresolved_mcu >= 0),
    updated_wall_s INTEGER NOT NULL CHECK(updated_wall_s >= 0),
    PRIMARY KEY (budget_period, owner_id)
) STRICT;

CREATE TRIGGER owner_monthly_usage_no_delete
BEFORE DELETE ON owner_monthly_usage
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on owner_monthly_usage');
END;

CREATE TABLE subject_monthly_unattributed (
    budget_period TEXT NOT NULL CHECK(length(budget_period) = 7),
    verified_subject_id TEXT NOT NULL CHECK(length(verified_subject_id) = 64),
    unattributed_mcu INTEGER NOT NULL DEFAULT 0 CHECK(unattributed_mcu >= 0),
    updated_wall_s INTEGER NOT NULL CHECK(updated_wall_s >= 0),
    PRIMARY KEY (budget_period, verified_subject_id)
) STRICT;

CREATE TRIGGER subject_monthly_unattributed_no_delete
BEFORE DELETE ON subject_monthly_unattributed
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on subject_monthly_unattributed');
END;

-- ---------------------------------------------------------------------------
-- Lease indexes and triggers. "Open" means not RELEASED and not VOIDED.
-- ---------------------------------------------------------------------------

-- D6 Option 6A: one open lease per lane over all accounts.
CREATE UNIQUE INDEX leases_one_active_per_lane
    ON leases(lane)
    WHERE state NOT IN ('RELEASED', 'VOIDED');

CREATE INDEX idx_leases_subject_lane_active
    ON leases(COALESCE(verified_subject_id, 'legacy:' || profile_id), lane)
    WHERE state NOT IN ('RELEASED', 'VOIDED');

CREATE UNIQUE INDEX leases_one_per_runtime
    ON leases(runtime_id)
    WHERE runtime_id IS NOT NULL;

CREATE TRIGGER leases_no_delete
BEFORE DELETE ON leases
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on leases (immutable lease history; blocks INSERT OR REPLACE)');
END;

CREATE TRIGGER leases_account_fk_insert
BEFORE INSERT ON leases
BEGIN
    SELECT CASE
        WHEN NOT EXISTS (SELECT 1 FROM accounts WHERE profile_id = NEW.profile_id)
        THEN RAISE(ABORT, 'unknown profile_id on leases')
    END;
END;

CREATE TRIGGER leases_account_fk_update
BEFORE UPDATE OF profile_id ON leases
BEGIN
    SELECT CASE
        WHEN NOT EXISTS (SELECT 1 FROM accounts WHERE profile_id = NEW.profile_id)
        THEN RAISE(ABORT, 'unknown profile_id on leases')
    END;
END;

CREATE TRIGGER leases_combined_rate_insert
BEFORE INSERT ON leases
WHEN NEW.state NOT IN ('RELEASED', 'VOIDED')
BEGIN
    SELECT CASE
        WHEN COALESCE((
            SELECT SUM(rate_max_mcu_h) FROM leases WHERE state NOT IN ('RELEASED', 'VOIDED')
        ), 0) + NEW.rate_max_mcu_h > 18000
        THEN RAISE(ABORT, 'combined surged rate exceeds 18000 mCU/h global cap')
    END;
END;

-- An update is checked only when it adds to the open rate. A ledger that was over the global
-- cap before this migration must still be able to stop and drain its leases.
CREATE TRIGGER leases_combined_rate_update
BEFORE UPDATE OF rate_max_mcu_h, state ON leases
WHEN NEW.state NOT IN ('RELEASED', 'VOIDED')
     AND (OLD.state IN ('RELEASED', 'VOIDED') OR NEW.rate_max_mcu_h > OLD.rate_max_mcu_h)
BEGIN
    SELECT CASE
        WHEN COALESCE((
            SELECT SUM(rate_max_mcu_h) FROM leases
            WHERE state NOT IN ('RELEASED', 'VOIDED') AND lease_id <> OLD.lease_id
        ), 0) + NEW.rate_max_mcu_h > 18000
        THEN RAISE(ABORT, 'combined surged rate exceeds 18000 mCU/h global cap')
    END;
END;

-- Who holds the lease, what it reserved, when it must end and when its release was confirmed
-- never change. `runtime_id`, `image_version`, `approval_id`, `stop_requested_wall_s` and
-- `settled_wall_s` are filled in later, so they are not here.
CREATE TRIGGER leases_identity_immutable
BEFORE UPDATE ON leases
WHEN NEW.profile_id IS NOT OLD.profile_id
  OR NEW.verified_subject_id IS NOT OLD.verified_subject_id
  OR NEW.owner_id IS NOT OLD.owner_id
  OR NEW.lane IS NOT OLD.lane
  OR NEW.hardware_key IS NOT OLD.hardware_key
  OR NEW.workload_profile IS NOT OLD.workload_profile
  OR NEW.ttl_s IS NOT OLD.ttl_s
  OR NEW.tail_s IS NOT OLD.tail_s
  OR NEW.reserved_mcu IS NOT OLD.reserved_mcu
  OR NEW.created_wall_s IS NOT OLD.created_wall_s
  OR NEW.rate_max_mcu_h IS NOT OLD.rate_max_mcu_h
  OR NEW.deadline_wall_s IS NOT OLD.deadline_wall_s
  OR NEW.deadline_monotonic_ns IS NOT OLD.deadline_monotonic_ns
  OR NEW.quarantined IS NOT OLD.quarantined
  OR NEW.sleep_policy IS NOT OLD.sleep_policy
  OR (OLD.release_confirmed_wall_s IS NOT NULL
      AND NEW.release_confirmed_wall_s IS NOT OLD.release_confirmed_wall_s)
BEGIN
    SELECT RAISE(ABORT, 'lease identity, reservation and release time are immutable');
END;

CREATE TRIGGER cs_monotone
BEFORE UPDATE OF state ON leases
BEGIN
    SELECT CASE
        WHEN OLD.state IN ('RELEASED', 'VOIDED') AND NEW.state <> OLD.state
            THEN RAISE(ABORT, 'cs_monotone: a terminal lease state is permanent')
        WHEN OLD.stop_requested_wall_s IS NOT NULL AND NEW.state IN ('STARTING', 'ACTIVE')
            THEN RAISE(ABORT, 'stop latch: a stopped lease cannot start or become active')
        -- VOIDED skips settlement. It needs proof that no runtime can exist.
        WHEN NEW.state = 'VOIDED' AND OLD.state <> 'VOIDED' AND (
                OLD.quarantined = 1 OR EXISTS (
                    SELECT 1 FROM provider_operations
                    WHERE lease_id = OLD.lease_id
                      AND op_kind = 'CREATE'
                      AND NOT (
                          state = 'INTENT'
                          OR (state = 'FAILED' AND definite_non_creating_refusal = 1)
                      )
                )
            )
            THEN RAISE(ABORT, 'anti-void: a runtime can exist for this lease')
        WHEN OLD.state = NEW.state THEN 1
        WHEN OLD.state = 'RESERVED'          AND NEW.state IN ('STARTING','STOP_REQUESTED','RELEASE_CONFIRMED','VOIDED') THEN 1
        WHEN OLD.state = 'STARTING'          AND NEW.state IN ('ACTIVE','UNKNOWN','STOP_REQUESTED','RELEASE_CONFIRMED','VOIDED') THEN 1
        WHEN OLD.state = 'ACTIVE'            AND NEW.state IN ('UNKNOWN','STOP_REQUESTED','RELEASE_CONFIRMED') THEN 1
        WHEN OLD.state = 'UNKNOWN'           AND NEW.state IN ('ACTIVE','STOP_REQUESTED','RELEASE_CONFIRMED') THEN 1
        WHEN OLD.state = 'STOP_REQUESTED'    AND NEW.state IN ('UNKNOWN','RELEASE_CONFIRMED') THEN 1
        WHEN OLD.state = 'RELEASE_CONFIRMED' AND NEW.state = 'SETTLING' THEN 1
        WHEN OLD.state = 'SETTLING'          AND NEW.state = 'RELEASED' THEN 1
        ELSE RAISE(ABORT, 'illegal lease state transition (cs_monotone)')
    END;
END;

CREATE TRIGGER leases_stop_latch_permanent
BEFORE UPDATE OF stop_requested_wall_s ON leases
WHEN OLD.stop_requested_wall_s IS NOT NULL AND NEW.stop_requested_wall_s IS NULL
BEGIN
    SELECT RAISE(ABORT, 'stop latch: a recorded stop request cannot be cleared');
END;

-- ---------------------------------------------------------------------------
-- Nonces of accepted human-approval proofs, so that a restart of the daemon does not permit a
-- replay. The daemon never removes a row: the wall clock can jump ahead and back.
-- ---------------------------------------------------------------------------

CREATE TABLE human_auth_nonces (
    nonce TEXT PRIMARY KEY,
    expires_wall_s INTEGER NOT NULL CHECK(expires_wall_s >= 0),
    consumed_wall_s INTEGER NOT NULL CHECK(consumed_wall_s >= 0)
) STRICT;

-- ---------------------------------------------------------------------------
-- Partitioned gate evidence. Older rows keep NULL and count as untrusted.
-- ---------------------------------------------------------------------------

ALTER TABLE account_gate_audit_seq ADD COLUMN verified_subject_id TEXT;
ALTER TABLE account_gate_audit_seq ADD COLUMN hardware_key TEXT;
ALTER TABLE account_gate_audit_seq ADD COLUMN image_version TEXT;
ALTER TABLE account_gate_audit_seq ADD COLUMN policy_rev INTEGER NOT NULL DEFAULT 0;
ALTER TABLE account_gate_audit_seq ADD COLUMN expires_wall_s INTEGER;
ALTER TABLE account_gate_audit_seq ADD COLUMN evidence_hash TEXT;
ALTER TABLE account_gate_audit_seq ADD COLUMN source TEXT;

CREATE TRIGGER account_gate_audit_seq_source_check
BEFORE INSERT ON account_gate_audit_seq
WHEN NEW.source IS NOT NULL
     AND NEW.source NOT IN ('DAEMON_INTERNAL', 'CALIBRATION_EXECUTOR', 'LEGACY_UNTRUSTED')
BEGIN
    SELECT RAISE(ABORT, 'invalid gate evidence source');
END;

CREATE INDEX idx_account_gate_evidence_v6
    ON account_gate_audit_seq(profile_id, gate_id, verified_subject_id, seq DESC);

-- A quarantined lease has no verified runtime, so its account needs reconciliation.
UPDATE ledger_state SET reconciliation_pending = 1
WHERE id = 1 AND EXISTS (SELECT 1 FROM leases WHERE quarantined = 1);

UPDATE account_ledger_state SET reconciliation_pending = 1
WHERE profile_id IN (SELECT profile_id FROM leases WHERE quarantined = 1);
