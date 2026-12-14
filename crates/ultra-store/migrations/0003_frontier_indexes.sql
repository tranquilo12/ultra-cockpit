-- Migration 0003: Covering indexes for append-only tables & explicit balance-recorded flag
ALTER TABLE ledger_state
    ADD COLUMN colab_balance_recorded INTEGER NOT NULL DEFAULT 0 CHECK(colab_balance_recorded IN (0, 1));

UPDATE ledger_state
SET colab_balance_recorded = 1
WHERE id = 1
  AND EXISTS (
    SELECT 1 FROM audit_events
    WHERE wall_s = ledger_state.balance_observed_wall_s
      AND summary GLOB 'Colab balance refreshed: *'
  );

CREATE INDEX IF NOT EXISTS idx_gate_audit_latest
    ON gate_audit_seq(gate_id, seq DESC);

CREATE INDEX IF NOT EXISTS idx_outbox_active
    ON effect_outbox(outbox_id ASC)
    WHERE status IN ('PENDING', 'DISPATCHED', 'FAILED');

CREATE INDEX IF NOT EXISTS idx_gcp_spend_active
    ON gcp_spend_ledger(state, created_wall_s DESC);

CREATE INDEX IF NOT EXISTS idx_bench_receipts_created
    ON bench_receipts(created_wall_s DESC);

CREATE INDEX IF NOT EXISTS idx_audit_events_wall
    ON audit_events(wall_s DESC);
