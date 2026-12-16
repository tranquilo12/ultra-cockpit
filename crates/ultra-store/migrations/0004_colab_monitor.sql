-- Observation order follows the single writer, even after a wall clock correction.
CREATE TABLE colab_checks (
    seq INTEGER PRIMARY KEY,
    auth TEXT NOT NULL,
    account_id TEXT,
    checked_wall_s INTEGER NOT NULL,
    success INTEGER NOT NULL CHECK (success IN (0, 1)),
    payload TEXT NOT NULL,
    CHECK (success = 0 OR account_id IS NOT NULL)
) STRICT;
CREATE INDEX colab_history ON colab_checks(auth, account_id, success, seq DESC);
CREATE INDEX colab_last_identity ON colab_checks(auth, seq DESC) WHERE account_id IS NOT NULL;

-- Older ledger_state rows have no proof of source or account. Preserve them as legacy data.
CREATE TABLE colab_manual (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    balance_mcu INTEGER NOT NULL CHECK (balance_mcu >= 0),
    observed_wall_s INTEGER NOT NULL
) STRICT;
