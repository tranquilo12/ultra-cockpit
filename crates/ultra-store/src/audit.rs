use rusqlite::{Transaction, params};
use crate::StoreError;

pub fn append_audit_event(
    tx: &Transaction<'_>,
    wall_s: i64,
    severity: &str,
    summary: &str,
) -> Result<i64, StoreError> {
    tx.execute(
        "INSERT INTO audit_events(wall_s, severity, summary) VALUES (?1, ?2, ?3)",
        params![wall_s, severity, summary],
    )?;
    Ok(tx.last_insert_rowid())
}
