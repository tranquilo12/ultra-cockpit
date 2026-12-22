//! SQLite 3.54+ STRICT + WAL single-writer ledger and short-transaction read-only snapshot store.
//!
//! No HTTP clients, no cloud credentials, and no `sqlite-vec` global extension loading live here.

pub mod audit;
pub mod gce;
pub mod migrations;
mod monitor;
pub mod outbox;
pub mod runtime_control;
pub mod snapshot;
pub mod writer;

use thiserror::Error;

pub use audit::append_audit_event;
pub use gce::{GceAdmissionOutcome, GceAdmissionRequest, GceLeaseRecord, GceOutboxItem, NewGceApproval};
pub use migrations::{CURRENT_SCHEMA_VERSION, MIGRATIONS, Migration, verify_and_apply_migrations};
pub use outbox::{
    NewOutboxEffect, OutboxStatus, PendingOutboxItem, enqueue_effect, mark_effect_status,
};
pub use runtime_control::{
    AbsentCheck, ApprovalRecord, AuditSeverity, CALIBRATION_MAX_RESERVATION_MCU,
    CALIBRATION_MAX_TTL_S, CheckReliability, CreateOperation, CreateResolution, CreateSend,
    G1_VALID_S, GATE_POLICY_REV, GateEvidenceRecord, NewApproval, OPERATOR_QUIET_PERIOD_S,
    ObservedRuntime, ProfileReconcile, ProviderOpKind, ProviderOpState, ProviderOperationRecord,
    ReleaseEvidence, ResolutionBranch, RuntimeAdmissionOutcome, RuntimeAdmissionRequest,
    RuntimeLeaseRecord, STOP_ALERT_FAILURES, SettlementOutcome, SettlementWindow, StopEffect,
    StopRecord, SubjectRemovals, TrustedGateSource, VerifiedColabReading, budget_period_utc,
    evidence_hash, lease_gate_detail,
};
pub use snapshot::{
    InMemoryTelemetry, LedgerReader, read_snapshot_with_in_memory_telemetry, search_rag_db,
};
pub use writer::{AgyAttributionOutcome, LedgerKind, LedgerWriter, OpenMode};

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error(
        "migration checksum mismatch for v{version} ({name}): expected {expected}, found {actual}"
    )]
    MigrationChecksumMismatch {
        version: i64,
        name: String,
        expected: String,
        actual: String,
    },
    #[error(
        "required sqlite pragma verification failed: {pragma} expected {expected}, got {actual}"
    )]
    PragmaVerificationFailed {
        pragma: &'static str,
        expected: &'static str,
        actual: String,
    },
    #[error("domain invariant rejected: {0}")]
    Domain(String),
    #[error("lease not found: {0}")]
    LeaseNotFound(String),
    #[error("owner not found: {0}")]
    OwnerNotFound(String),
    #[error("idempotency key conflict: {0}")]
    IdempotencyConflict(String),
    #[error("ledger schema version {found} is newer than the supported version {max_supported}")]
    UnsupportedSchemaVersion { found: i64, max_supported: i64 },
    #[error(
        "ledger kind mismatch: this is a {found} ledger, but a {requested} ledger was requested"
    )]
    LedgerKindMismatch {
        found: LedgerKind,
        requested: LedgerKind,
    },
}
