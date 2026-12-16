-- Migration 0005: Multi-account registry, per-account isolated safety triggers, and cached Agy/GCP state.
-- Enforces Decision 2A (per-account hard floors + cross-account 13-owner project pool)
-- and Decision 3A (live active + timestamped cached inactive agy quota snapshot).

CREATE TABLE accounts (
    profile_id TEXT PRIMARY KEY CHECK(length(profile_id) >= 1 AND length(profile_id) <= 32),
    alias TEXT NOT NULL UNIQUE CHECK(length(alias) >= 1 AND length(alias) <= 32),
    short_code TEXT NOT NULL UNIQUE CHECK(length(short_code) >= 1 AND length(short_code) <= 6),
    display_order INTEGER NOT NULL CHECK(display_order >= 0),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0, 1)),
    colab_auth TEXT NOT NULL DEFAULT 'oauth' CHECK(colab_auth IN ('oauth', 'adc')),
    keychain_service TEXT NOT NULL DEFAULT 'ultra-cockpit.colab',
    keychain_account TEXT NOT NULL,
    gcp_project_id TEXT,
    bq_billing_table TEXT,
    gcloud_config TEXT,
    adc_credentials_path TEXT,
    verified_subject_id TEXT CHECK(verified_subject_id IS NULL OR length(verified_subject_id) = 64),
    created_wall_s INTEGER NOT NULL DEFAULT 0 CHECK(created_wall_s >= 0)
) STRICT;

CREATE TRIGGER accounts_no_delete
BEFORE DELETE ON accounts
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on accounts (disable account instead)');
END;

-- Pre-seed Personal (PER) inheriting existing google-colab-cli Keychain slot and LSC (LSC) in an isolated slot.
INSERT OR IGNORE INTO accounts(
    profile_id, alias, short_code, display_order, enabled, colab_auth,
    keychain_service, keychain_account, created_wall_s
) VALUES
    ('per', 'Personal', 'PER', 0, 1, 'oauth', 'google-colab-cli', 'oauth_token', 0),
    ('lsc', 'LSC', 'LSC', 1, 1, 'oauth', 'ultra-cockpit.colab', 'lsc', 0);

UPDATE accounts
SET verified_subject_id = (
    SELECT account_id
    FROM colab_checks
    WHERE account_id IS NOT NULL
    ORDER BY seq DESC
    LIMIT 1
)
WHERE profile_id = 'per'
  AND verified_subject_id IS NULL
  AND EXISTS (SELECT 1 FROM colab_checks WHERE account_id IS NOT NULL);

CREATE TABLE account_ledger_state (
    profile_id TEXT PRIMARY KEY REFERENCES accounts(profile_id),
    observed_balance_mcu INTEGER NOT NULL DEFAULT 1000000 CHECK(observed_balance_mcu >= 0),
    balance_observed_wall_s INTEGER NOT NULL DEFAULT 0 CHECK(balance_observed_wall_s >= 0),
    colab_balance_recorded INTEGER NOT NULL DEFAULT 0 CHECK(colab_balance_recorded IN (0, 1)),
    expiring_tranche_mcu INTEGER NOT NULL DEFAULT 0 CHECK(expiring_tranche_mcu >= 0),
    oldest_tranche_age_days INTEGER NOT NULL DEFAULT 1 CHECK(oldest_tranche_age_days >= 0),
    unsettled_delayed_charges_mcu INTEGER NOT NULL DEFAULT 0 CHECK(unsettled_delayed_charges_mcu >= 0),
    reconciliation_pending INTEGER NOT NULL DEFAULT 0 CHECK(reconciliation_pending IN (0, 1)),
    last_release_confirmed_wall_s INTEGER,
    colab_socket_state TEXT NOT NULL DEFAULT 'UNKNOWN' CHECK(colab_socket_state IN ('PASS','STALE','VIOLATION','UNKNOWN')),
    colab_socket_detail TEXT NOT NULL DEFAULT 'Not yet probed'
) STRICT;

CREATE TRIGGER account_ledger_state_no_delete
BEFORE DELETE ON account_ledger_state
BEGIN
    SELECT RAISE(ABORT, 'DELETE forbidden on account_ledger_state');
END;

-- Backfill Personal from singleton ledger_state when upgrading an existing v4 database.
INSERT OR IGNORE INTO account_ledger_state(
    profile_id, observed_balance_mcu, balance_observed_wall_s, colab_balance_recorded,
    expiring_tranche_mcu, oldest_tranche_age_days, unsettled_delayed_charges_mcu,
    reconciliation_pending, last_release_confirmed_wall_s, colab_socket_state, colab_socket_detail
)
SELECT
    'per', observed_balance_mcu, balance_observed_wall_s, colab_balance_recorded,
    expiring_tranche_mcu, oldest_tranche_age_days, unsettled_delayed_charges_mcu,
    reconciliation_pending, last_release_confirmed_wall_s, colab_socket_state, colab_socket_detail
FROM ledger_state
WHERE id = 1;

INSERT OR IGNORE INTO account_ledger_state(profile_id)
SELECT profile_id FROM accounts;

CREATE TABLE account_colab_manual (
    profile_id TEXT PRIMARY KEY REFERENCES accounts(profile_id),
    balance_mcu INTEGER NOT NULL CHECK(balance_mcu >= 0),
    observed_wall_s INTEGER NOT NULL CHECK(observed_wall_s >= 0)
) STRICT;

INSERT OR IGNORE INTO account_colab_manual(profile_id, balance_mcu, observed_wall_s)
SELECT 'per', balance_mcu, observed_wall_s
FROM colab_manual
WHERE id = 1;

CREATE TABLE account_agy_cache (
    profile_id TEXT PRIMARY KEY REFERENCES accounts(profile_id),
    is_active_cli_account INTEGER NOT NULL DEFAULT 0 CHECK(is_active_cli_account IN (0, 1)),
    observed_wall_s INTEGER NOT NULL DEFAULT 0 CHECK(observed_wall_s >= 0),
    ok INTEGER NOT NULL DEFAULT 0 CHECK(ok IN (0, 1)),
    payload_json TEXT NOT NULL DEFAULT ''
) STRICT;

CREATE UNIQUE INDEX account_agy_one_active
    ON account_agy_cache(is_active_cli_account)
    WHERE is_active_cli_account = 1;

INSERT OR IGNORE INTO account_agy_cache(profile_id, is_active_cli_account, observed_wall_s, ok, payload_json)
SELECT 'per', 1, observed_wall_s, ok, payload_json
FROM live_telemetry_cache
WHERE source_key = 'agy_quota';

INSERT OR IGNORE INTO account_agy_cache(profile_id, is_active_cli_account, observed_wall_s, ok, payload_json)
VALUES ('per', 1, 0, 0, '');

CREATE TABLE account_telemetry_cache (
    profile_id TEXT NOT NULL REFERENCES accounts(profile_id),
    source_key TEXT NOT NULL CHECK(source_key IN ('gcp_billing', 'colab_api')),
    observed_wall_s INTEGER NOT NULL CHECK(observed_wall_s >= 0),
    ok INTEGER NOT NULL CHECK(ok IN (0, 1)),
    payload_json TEXT NOT NULL,
    PRIMARY KEY (profile_id, source_key)
) STRICT;

INSERT OR IGNORE INTO account_telemetry_cache(profile_id, source_key, observed_wall_s, ok, payload_json)
SELECT 'per', source_key, observed_wall_s, ok, payload_json
FROM live_telemetry_cache
WHERE source_key IN ('gcp_billing', 'colab_api');

CREATE TABLE account_gate_audit_seq (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    profile_id TEXT NOT NULL REFERENCES accounts(profile_id),
    gate_id TEXT NOT NULL CHECK(gate_id IN ('G1','G2','G3','G4','G5','G6','G7','G8','G9','G10','G11','G12')),
    status TEXT NOT NULL CHECK(status IN ('PASS','FAIL','STALE','PENDING')),
    tail_s_unlocked INTEGER CHECK(tail_s_unlocked IS NULL OR tail_s_unlocked >= 960),
    evidence_summary TEXT NOT NULL,
    detail TEXT NOT NULL,
    verified_wall_s INTEGER NOT NULL CHECK(verified_wall_s >= 0)
) STRICT;

CREATE INDEX idx_account_gate_audit_latest
    ON account_gate_audit_seq(profile_id, gate_id, seq DESC);

CREATE TRIGGER account_gate_audit_seq_no_update
BEFORE UPDATE ON account_gate_audit_seq
BEGIN
    SELECT RAISE(ABORT, 'account_gate_audit_seq is append-only');
END;

CREATE TRIGGER account_gate_audit_seq_no_delete
BEFORE DELETE ON account_gate_audit_seq
BEGIN
    SELECT RAISE(ABORT, 'account_gate_audit_seq is append-only');
END;

-- Partition Colab observations by profile_id while keeping existing rows under 'per'.
ALTER TABLE colab_checks ADD COLUMN profile_id TEXT NOT NULL DEFAULT 'per';
CREATE INDEX colab_checks_profile_seq ON colab_checks(profile_id, seq DESC);
CREATE INDEX colab_checks_profile_history ON colab_checks(profile_id, auth, account_id, success, seq DESC);

CREATE TRIGGER colab_checks_account_fk_insert
BEFORE INSERT ON colab_checks
BEGIN
    SELECT CASE
        WHEN NOT EXISTS (SELECT 1 FROM accounts WHERE profile_id = NEW.profile_id)
        THEN RAISE(ABORT, 'unknown profile_id on colab_checks')
    END;
END;

-- Partition Colab leases by profile_id: independent 1 GPU + 1 TPU and 18,000 mCU/h cap per account.
ALTER TABLE leases ADD COLUMN profile_id TEXT NOT NULL DEFAULT 'per';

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

DROP INDEX leases_one_active_per_lane;
CREATE UNIQUE INDEX leases_one_active_per_account_lane
    ON leases(profile_id, lane)
    WHERE state <> 'RELEASED';

DROP TRIGGER leases_combined_rate_insert;
CREATE TRIGGER leases_combined_rate_insert
BEFORE INSERT ON leases
WHEN NEW.state <> 'RELEASED'
BEGIN
    SELECT CASE
        WHEN COALESCE((
            SELECT SUM(rate_max_mcu_h)
            FROM leases
            WHERE state <> 'RELEASED' AND profile_id = NEW.profile_id
        ), 0) + NEW.rate_max_mcu_h > 18000
        THEN RAISE(ABORT, 'combined surged rate exceeds 18000 mCU/h cap for account')
    END;
END;

DROP TRIGGER leases_combined_rate_update;
CREATE TRIGGER leases_combined_rate_update
BEFORE UPDATE OF rate_max_mcu_h, state, profile_id ON leases
WHEN NEW.state <> 'RELEASED'
BEGIN
    SELECT CASE
        WHEN COALESCE((
            SELECT SUM(rate_max_mcu_h)
            FROM leases
            WHERE state <> 'RELEASED' AND profile_id = NEW.profile_id AND lease_id <> OLD.lease_id
        ), 0) + NEW.rate_max_mcu_h > 18000
        THEN RAISE(ABORT, 'combined surged rate exceeds 18000 mCU/h cap for account')
    END;
END;

-- Partition GCP spend ledger by profile_id: independent $36.00 active ceiling per account.
ALTER TABLE gcp_spend_ledger ADD COLUMN profile_id TEXT NOT NULL DEFAULT 'per';

CREATE TRIGGER gcp_spend_account_fk_insert
BEFORE INSERT ON gcp_spend_ledger
BEGIN
    SELECT CASE
        WHEN NOT EXISTS (SELECT 1 FROM accounts WHERE profile_id = NEW.profile_id)
        THEN RAISE(ABORT, 'unknown profile_id on gcp_spend_ledger')
    END;
END;

DROP TRIGGER gcp_spend_ceiling_insert;
CREATE TRIGGER gcp_spend_ceiling_insert
BEFORE INSERT ON gcp_spend_ledger
WHEN NEW.state <> 'CANCELLED'
BEGIN
    SELECT CASE
        WHEN COALESCE((
            SELECT SUM(CASE WHEN state = 'SETTLED' THEN settled_uusd ELSE reserved_uusd END)
            FROM gcp_spend_ledger
            WHERE state <> 'CANCELLED' AND profile_id = NEW.profile_id
        ), 0) + NEW.reserved_uusd > 36000000
        THEN RAISE(ABORT, 'GCP active ceiling ($36.00 / 36,000,000 uUSD) exceeded for account')
    END;
END;

CREATE INDEX idx_gcp_spend_profile_active
    ON gcp_spend_ledger(profile_id, state, created_wall_s DESC);
