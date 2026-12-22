-- Migration 0008: Phase 1 Standard GCE builder VMs + RedOrca ($3.00/mo) budget transfer
--   - Populated-DB budget transfer: mag-collector -$1.50, interior-architect -$1.50, RedOrca +$3.00
--   - Single-transition guard on gcp_spend_ledger (prevents double-count / post-settlement edits)
--   - Separate STRICT tables: gce_approvals, gce_leases, gce_outbox

-- Populated-DB transfer & conservation guard:
--   - has_gcp_budgets = 1 whenever any owner carries a positive GCP allocation.
--   - needs_transfer = 1 when has_gcp_budgets = 1 and RedOrca is absent.
--   - Positive-budget ledgers MUST total $36.00 before AND after migration even if RedOrca exists.
CREATE TEMP TABLE _mig0008_pre (
    has_gcp_budgets INTEGER NOT NULL,
    needs_transfer INTEGER NOT NULL,
    total_before INTEGER NOT NULL,
    donors_ok INTEGER NOT NULL
);

INSERT INTO _mig0008_pre (has_gcp_budgets, needs_transfer, total_before, donors_ok)
SELECT
    CASE
        WHEN EXISTS (SELECT 1 FROM owner_budgets WHERE gcp_limit_uusd > 0)
        THEN 1 ELSE 0
    END,
    CASE
        WHEN EXISTS (SELECT 1 FROM owner_budgets WHERE gcp_limit_uusd > 0)
         AND NOT EXISTS (SELECT 1 FROM owner_budgets WHERE owner_id = 'RedOrca')
        THEN 1 ELSE 0
    END,
    COALESCE((SELECT SUM(gcp_limit_uusd) FROM owner_budgets), 0),
    CASE
        WHEN (
            SELECT COUNT(*) FROM owner_budgets b
             WHERE b.owner_id IN ('mag-collector', 'interior-architect')
               AND (
                   b.gcp_limit_uusd
                   - b.gcp_used_uusd
                   - COALESCE((
                       SELECT SUM(s.reserved_uusd)
                         FROM gcp_spend_ledger s
                        WHERE s.owner_id = b.owner_id AND s.state = 'RESERVED'
                   ), 0)
               ) >= 1500000
        ) = 2
        THEN 1 ELSE 0
    END;

CREATE TEMP TABLE _mig0008_guard (
    ok INTEGER NOT NULL CHECK(ok = 1)
);

INSERT INTO _mig0008_guard (ok)
SELECT CASE
    WHEN has_gcp_budgets = 0 OR (total_before = 36000000 AND (needs_transfer = 0 OR donors_ok = 1))
    THEN 1 ELSE 0
END FROM _mig0008_pre;

UPDATE owner_budgets
   SET gcp_limit_uusd = gcp_limit_uusd - 1500000
 WHERE owner_id IN ('mag-collector', 'interior-architect')
   AND (SELECT needs_transfer FROM _mig0008_pre) = 1;

INSERT INTO owner_budgets (
    owner_id, colab_limit_mcu, colab_used_mcu, gcp_limit_uusd, gcp_used_uusd,
    flow_video_limit, flow_video_used, flow_music_limit, flow_music_used
)
SELECT 'RedOrca', 0, 0, 3000000, 0, 0, 0, 0, 0
 WHERE (SELECT needs_transfer FROM _mig0008_pre) = 1;

INSERT INTO _mig0008_guard (ok)
SELECT CASE
    WHEN has_gcp_budgets = 0 OR COALESCE((SELECT SUM(gcp_limit_uusd) FROM owner_budgets), 0) = 36000000
    THEN 1 ELSE 0
END FROM _mig0008_pre;

DROP TABLE _mig0008_guard;
DROP TABLE _mig0008_pre;

-- Replace legacy lifetime ceiling trigger with the UTC monthly rule matching admission.
DROP TRIGGER gcp_spend_ceiling_insert;
CREATE TRIGGER gcp_spend_ceiling_insert
BEFORE INSERT ON gcp_spend_ledger
WHEN NEW.state <> 'CANCELLED'
BEGIN
    SELECT CASE
        WHEN COALESCE((
            SELECT SUM(CASE WHEN state = 'SETTLED' THEN settled_uusd ELSE reserved_uusd END)
            FROM gcp_spend_ledger
            WHERE state <> 'CANCELLED'
              AND profile_id = NEW.profile_id
              AND (
                  state = 'RESERVED'
                  OR strftime('%Y-%m', COALESCE(settled_wall_s, created_wall_s), 'unixepoch')
                     = strftime('%Y-%m', NEW.created_wall_s, 'unixepoch')
              )
        ), 0) + NEW.reserved_uusd > 36000000
        THEN RAISE(ABORT, 'GCP active ceiling ($36.00 / 36,000,000 uUSD) exceeded for account')
    END;
END;

-- Single-transition guard on gcp_spend_ledger: RESERVED -> SETTLED | CANCELLED exactly once.
CREATE TRIGGER gcp_spend_ledger_update_guard
BEFORE UPDATE ON gcp_spend_ledger
BEGIN
    SELECT CASE
        WHEN NEW.entry_id IS NOT OLD.entry_id
          OR NEW.idempotency_key IS NOT OLD.idempotency_key
          OR NEW.owner_id IS NOT OLD.owner_id
          OR NEW.project_id IS NOT OLD.project_id
          OR NEW.route IS NOT OLD.route
          OR NEW.reserved_uusd IS NOT OLD.reserved_uusd
          OR NEW.created_wall_s IS NOT OLD.created_wall_s
          OR NEW.profile_id IS NOT OLD.profile_id
            THEN RAISE(ABORT, 'gcp_spend_ledger immutable columns cannot change')
        WHEN OLD.state <> 'RESERVED'
            THEN RAISE(ABORT, 'gcp_spend_ledger row is already terminal')
        WHEN NEW.state NOT IN ('SETTLED', 'CANCELLED')
            THEN RAISE(ABORT, 'gcp_spend_ledger invalid transition from RESERVED')
        WHEN NEW.state = 'SETTLED' AND (NEW.settled_uusd IS NULL OR NEW.settled_uusd < 0 OR NEW.settled_wall_s IS NULL)
            THEN RAISE(ABORT, 'gcp_spend_ledger SETTLED requires settled_uusd and settled_wall_s')
        WHEN NEW.state = 'CANCELLED' AND NEW.settled_wall_s IS NULL
            THEN RAISE(ABORT, 'gcp_spend_ledger CANCELLED requires settled_wall_s')
    END;
END;

CREATE TABLE gce_approvals (
    approval_id TEXT PRIMARY KEY,
    profile_id TEXT NOT NULL REFERENCES accounts(profile_id),
    verified_subject_id TEXT NOT NULL CHECK(length(verified_subject_id) = 64),
    owner_id TEXT NOT NULL REFERENCES owner_budgets(owner_id),
    spec_json TEXT NOT NULL,
    max_ttl_s INTEGER NOT NULL CHECK(max_ttl_s > 0 AND max_ttl_s <= 3600),
    max_reservation_uusd INTEGER NOT NULL CHECK(max_reservation_uusd > 0),
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0),
    expires_wall_s INTEGER NOT NULL CHECK(expires_wall_s >= 0),
    consumed_by_lease_id TEXT,
    consumed_wall_s INTEGER,
    revoked_wall_s INTEGER,
    human_auth_nonce TEXT NOT NULL UNIQUE,
    canonical_request_sha256 TEXT NOT NULL
) STRICT;

CREATE TRIGGER gce_approvals_no_delete
BEFORE DELETE ON gce_approvals
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on gce_approvals');
END;

CREATE TRIGGER gce_approvals_immutable
BEFORE UPDATE ON gce_approvals
BEGIN
    SELECT CASE
        WHEN NEW.approval_id IS NOT OLD.approval_id
          OR NEW.profile_id IS NOT OLD.profile_id
          OR NEW.verified_subject_id IS NOT OLD.verified_subject_id
          OR NEW.owner_id IS NOT OLD.owner_id
          OR NEW.spec_json IS NOT OLD.spec_json
          OR NEW.max_ttl_s IS NOT OLD.max_ttl_s
          OR NEW.max_reservation_uusd IS NOT OLD.max_reservation_uusd
          OR NEW.created_wall_s IS NOT OLD.created_wall_s
          OR NEW.expires_wall_s IS NOT OLD.expires_wall_s
          OR NEW.human_auth_nonce IS NOT OLD.human_auth_nonce
          OR NEW.canonical_request_sha256 IS NOT OLD.canonical_request_sha256
            THEN RAISE(ABORT, 'gce approval bindings are immutable')
        WHEN OLD.consumed_by_lease_id IS NOT NULL OR OLD.revoked_wall_s IS NOT NULL
            THEN RAISE(ABORT, 'gce approval already consumed or revoked')
    END;
END;

CREATE TABLE gce_leases (
    lease_id TEXT PRIMARY KEY,
    idempotency_key TEXT NOT NULL UNIQUE,
    profile_id TEXT NOT NULL REFERENCES accounts(profile_id),
    verified_subject_id TEXT NOT NULL CHECK(length(verified_subject_id) = 64),
    owner_id TEXT NOT NULL REFERENCES owner_budgets(owner_id),
    approval_id TEXT NOT NULL REFERENCES gce_approvals(approval_id),
    spend_entry_id INTEGER NOT NULL REFERENCES gcp_spend_ledger(entry_id),
    build_id TEXT NOT NULL UNIQUE,
    request_uuid TEXT NOT NULL UNIQUE,
    instance_name TEXT NOT NULL UNIQUE,
    numeric_instance_id TEXT,
    project_id TEXT NOT NULL,
    zone TEXT NOT NULL,
    machine_type TEXT NOT NULL,
    disk_size_gb INTEGER NOT NULL CHECK(disk_size_gb >= 20 AND disk_size_gb <= 100),
    provisioning_model TEXT NOT NULL CHECK(provisioning_model = 'STANDARD'),
    spec_json TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN (
        'RESERVED',
        'STARTING',
        'RUNNING',
        'UNKNOWN',
        'STOP_REQUESTED',
        'RELEASE_CONFIRMED',
        'SETTLED',
        'VOIDED'
    )),
    sleep_policy TEXT NOT NULL DEFAULT 'STOP_ON_SLEEP'
        CHECK(sleep_policy IN ('STOP_ON_SLEEP', 'KEEP_RUNNING')),
    hourly_rate_uusd INTEGER NOT NULL CHECK(hourly_rate_uusd > 0),
    reserved_uusd INTEGER NOT NULL CHECK(reserved_uusd > 0),
    settled_uusd INTEGER CHECK(settled_uusd IS NULL OR settled_uusd >= 0),
    ttl_s INTEGER NOT NULL CHECK(ttl_s > 0 AND ttl_s <= 3600),
    tail_s INTEGER NOT NULL CHECK(tail_s >= 0),
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0),
    started_wall_s INTEGER,
    deadline_wall_s INTEGER,
    deadline_monotonic_ns INTEGER CHECK(deadline_monotonic_ns IS NULL OR deadline_monotonic_ns >= 0),
    stop_requested_wall_s INTEGER,
    release_confirmed_wall_s INTEGER,
    settled_wall_s INTEGER,
    create_operation_name TEXT,
    create_sent INTEGER NOT NULL DEFAULT 0 CHECK(create_sent IN (0, 1)),
    create_refused INTEGER NOT NULL DEFAULT 0 CHECK(create_refused IN (0, 1)),
    create_outcome TEXT NOT NULL DEFAULT 'UNSENT' CHECK(create_outcome IN (
        'UNSENT',
        'DISPATCHED',
        'OPERATION_PENDING',
        'SUCCEEDED',
        'REFUSED',
        'AMBIGUOUS'
    )),
    last_create_attempt_wall_s INTEGER,
    absence_checks INTEGER NOT NULL DEFAULT 0 CHECK(absence_checks >= 0),
    first_absence_wall_s INTEGER,
    output_manifest_uri TEXT NOT NULL UNIQUE,
    last_error TEXT,
    CHECK(NOT (state = 'RESERVED' AND create_sent = 1)),
    CHECK(numeric_instance_id IS NULL OR (length(numeric_instance_id) > 0 AND numeric_instance_id NOT GLOB '*[^0-9]*')),
    CHECK(create_outcome <> 'OPERATION_PENDING' OR (create_operation_name IS NOT NULL AND length(create_operation_name) > 0))
) STRICT;

CREATE TRIGGER gce_leases_no_delete
BEFORE DELETE ON gce_leases
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on gce_leases');
END;

CREATE TRIGGER gce_leases_guard
BEFORE UPDATE ON gce_leases
BEGIN
    SELECT CASE
        WHEN OLD.state IN ('SETTLED', 'VOIDED')
            THEN RAISE(ABORT, 'gce lease is terminal')
        WHEN OLD.stop_requested_wall_s IS NOT NULL AND NEW.stop_requested_wall_s IS NULL
            THEN RAISE(ABORT, 'gce stop latch is permanent')
        WHEN OLD.stop_requested_wall_s IS NOT NULL AND NEW.state IN ('STARTING', 'RUNNING')
            THEN RAISE(ABORT, 'stopped gce lease cannot restart')
        WHEN NEW.state = 'VOIDED' AND OLD.create_sent = 1 AND NEW.create_refused = 0
            THEN RAISE(ABORT, 'sent gce create cannot be voided without proven refusal')
        WHEN NEW.state = 'RELEASE_CONFIRMED' AND NEW.create_outcome IN ('DISPATCHED', 'OPERATION_PENDING')
            THEN RAISE(ABORT, 'cannot confirm GCE release while create is dispatched or pending')
        WHEN NEW.state = 'RELEASE_CONFIRMED' AND NEW.create_outcome = 'AMBIGUOUS' AND NEW.absence_checks < 2
            THEN RAISE(ABORT, 'cannot confirm GCE release for ambiguous create before 2 absence checks')
        WHEN OLD.create_outcome = 'OPERATION_PENDING' AND NEW.create_outcome IN ('UNSENT', 'DISPATCHED', 'AMBIGUOUS')
            THEN RAISE(ABORT, 'gce create_outcome cannot regress from OPERATION_PENDING')
        WHEN OLD.create_outcome = 'DISPATCHED' AND NEW.create_outcome = 'UNSENT'
            THEN RAISE(ABORT, 'gce create_outcome cannot regress from DISPATCHED')
        WHEN OLD.create_outcome = 'SUCCEEDED' AND NEW.create_outcome IN ('DISPATCHED', 'OPERATION_PENDING', 'AMBIGUOUS', 'REFUSED')
            THEN RAISE(ABORT, 'gce create_outcome cannot regress from SUCCEEDED')
        WHEN OLD.create_outcome = 'REFUSED' AND NEW.create_outcome <> 'REFUSED'
            THEN RAISE(ABORT, 'gce create_outcome cannot change from REFUSED')
    END;
END;

CREATE TABLE gce_reconciliation_holds (
    hold_id INTEGER PRIMARY KEY AUTOINCREMENT,
    lease_id TEXT NOT NULL REFERENCES gce_leases(lease_id),
    reason TEXT NOT NULL,
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0),
    cleared_wall_s INTEGER,
    cleared_note TEXT
) STRICT;

CREATE TRIGGER gce_reconciliation_holds_no_delete
BEFORE DELETE ON gce_reconciliation_holds
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on gce_reconciliation_holds');
END;

CREATE TABLE gce_outbox (
    outbox_id INTEGER PRIMARY KEY AUTOINCREMENT,
    idempotency_key TEXT NOT NULL UNIQUE,
    lease_id TEXT NOT NULL REFERENCES gce_leases(lease_id),
    effect_kind TEXT NOT NULL CHECK(effect_kind IN ('CREATE_INSTANCE', 'DELETE_INSTANCE')),
    request_uuid TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'PENDING' CHECK(status IN ('PENDING', 'DISPATCHED', 'ACKED', 'FAILED')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
    last_error TEXT,
    created_wall_s INTEGER NOT NULL CHECK(created_wall_s >= 0),
    updated_wall_s INTEGER NOT NULL CHECK(updated_wall_s >= 0)
) STRICT;

CREATE TRIGGER gce_outbox_acked_immutable
BEFORE UPDATE ON gce_outbox
WHEN OLD.status = 'ACKED' AND NEW.status <> 'ACKED'
BEGIN
    SELECT RAISE(ABORT, 'acknowledged gce_outbox row cannot revert');
END;

CREATE INDEX idx_gce_leases_state ON gce_leases(state, created_wall_s DESC);
CREATE INDEX idx_gce_outbox_pending ON gce_outbox(effect_kind, status, outbox_id ASC);
