use crate::StoreError;
use rusqlite::{Transaction, params};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxStatus {
    Pending,
    Dispatched,
    Acked,
    Failed,
}

impl OutboxStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "PENDING",
            Self::Dispatched => "DISPATCHED",
            Self::Acked => "ACKED",
            Self::Failed => "FAILED",
        }
    }
}

pub struct NewOutboxEffect<'a> {
    pub idempotency_key: &'a str,
    pub lease_id: &'a str,
    pub effect_kind: &'a str,
    pub payload_json: &'a str,
    pub wall_s: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOutboxItem {
    pub outbox_id: i64,
    pub lease_id: String,
    pub effect_kind: String,
    pub payload_json: String,
    pub attempts: i64,
}

pub fn enqueue_effect(
    tx: &Transaction<'_>,
    effect: NewOutboxEffect<'_>,
) -> Result<i64, StoreError> {
    // Idempotent insert: if idempotency_key already exists, return its outbox_id.
    if let Ok(existing_id) = tx.query_row(
        "SELECT outbox_id FROM effect_outbox WHERE idempotency_key = ?1",
        params![effect.idempotency_key],
        |r| r.get::<_, i64>(0),
    ) {
        return Ok(existing_id);
    }

    tx.execute(
        "INSERT INTO effect_outbox( 
            idempotency_key, lease_id, effect_kind, payload_json, status, attempts, created_wall_s, updated_wall_s 
         ) VALUES (?1, ?2, ?3, ?4, 'PENDING', 0, ?5, ?5)",
        params![
            effect.idempotency_key,
            effect.lease_id,
            effect.effect_kind,
            effect.payload_json,
            effect.wall_s,
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

pub fn mark_effect_status(
    tx: &Transaction<'_>,
    outbox_id: i64,
    status: OutboxStatus,
    wall_s: i64,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE effect_outbox SET status = ?1, attempts = attempts + 1, updated_wall_s = ?2 WHERE outbox_id = ?3",
        params![status.as_str(), wall_s, outbox_id],
    )?;
    Ok(())
}
