-- Migration 0007: Verified email digest on accounts and attribution digest on account_agy_cache.
-- Prevents silent cross-account agy quota contamination when the signed-in agy CLI account
-- differs from the previously tagged profile.

ALTER TABLE accounts ADD COLUMN verified_email_hash TEXT
    CHECK(verified_email_hash IS NULL OR length(verified_email_hash) = 64);

ALTER TABLE account_agy_cache ADD COLUMN verified_email_hash TEXT
    CHECK(verified_email_hash IS NULL OR length(verified_email_hash) = 64);

-- Clear unverified pre-v7 agy cache attributions so stale or misattributed quotas are never
-- displayed under the wrong account after upgrading. The next live agy poll re-populates the
-- verified signed-in account automatically.
UPDATE account_agy_cache
SET is_active_cli_account = 0,
    observed_wall_s = 0,
    ok = 0,
    payload_json = ''
WHERE verified_email_hash IS NULL;
