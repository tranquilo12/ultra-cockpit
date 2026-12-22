//! Versioned IPC contracts, read-only snapshots, and operator command envelopes.
//!
//! No database connections, no network stacks, and no business mutations live here.

pub mod public_snapshot;
pub mod shm;
pub mod v4;

pub use public_snapshot::{
    PublicAccountView, PublicAuditSummary, PublicColabServiceView, PublicDoctorCheckView,
    PublicDoctorSummary, PublicGateView, PublicLeaseView, PublicOwnerBudgetView,
    PublicServiceView, PublicSettlementView, PublicSnapshot,
};
pub use v4::{
    AccountUpsertRequest, ApprovalKind, ApprovalSummaryView, CalibrationApprovalRequest,
    G3_IDLE_CUTOFF_JOB_LABEL, GceApprovalRequest, GceApprovalSummaryView, GceLeaseRequest,
    GceLeaseView, GceStatusView, HardwareCatalogItemView, HumanAuthProof, InternalDaemonCommand,
    IpcTier, OwnerMonthlyUsageView, PROTOCOL_VERSION_V4, ProviderOperationState, PublicIpcEnvelope,
    PublicIpcPayload, PublicIpcRequest, PublicIpcResponse, RuntimeApprovalRequest,
    RuntimeConnectionView, RuntimeLeaseRequest, RuntimeLeaseV4View, SettlementRecordView,
    StopStage, StopStageEventView, StopTimelineView,
};

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use ultra_domain::{
    Accelerator, AdmissionDecision, BenchVerdict, DataTier, FlowCredits, LaneKind, LeaseState,
    MicroUsd, MilliCu, Provenance, Seconds,
};

pub const PROTOCOL_VERSION: u32 = 3;
pub const DEFAULT_PROFILE_ID: &str = "per";
pub const SECONDARY_PROFILE_ID: &str = "lsc";
pub const IPC_MAGIC: [u8; 2] = [0x55, 0x43]; // "UC"
pub const MAX_IPC_FRAME_BYTES: usize = 1_048_576;

pub fn default_profile_id() -> String {
    DEFAULT_PROFILE_ID.to_string()
}

pub fn encode_postcard_frame<T: Serialize>(value: &T) -> Result<Vec<u8>, String> {
    let payload = postcard::to_allocvec(value).map_err(|e| format!("postcard encode error: {e}"))?;
    if payload.len() > MAX_IPC_FRAME_BYTES {
        return Err(format!(
            "IPC frame size {} exceeds max {} bytes",
            payload.len(),
            MAX_IPC_FRAME_BYTES
        ));
    }
    let mut out = Vec::with_capacity(6 + payload.len());
    out.extend_from_slice(&IPC_MAGIC);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

pub fn decode_postcard_payload<'de, T: Deserialize<'de>>(bytes: &'de [u8]) -> Result<T, String> {
    postcard::from_bytes(bytes).map_err(|e| format!("postcard decode error: {e}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AdmissionBannerState {
    Allow,
    Hold,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SocketEvidenceState {
    Pass,
    Stale,
    Violation,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GateStatus {
    Pass,
    Fail,
    Stale,
    Pending,
}

impl GateStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Stale => "STALE",
            Self::Pending => "PENDING",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "PASS" => Some(Self::Pass),
            "FAIL" => Some(Self::Fail),
            "STALE" => Some(Self::Stale),
            "PENDING" => Some(Self::Pending),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseView {
    pub lease_id: String,
    #[serde(default = "default_profile_id")]
    pub account_id: String,
    pub owner_id: String,
    pub lane: LaneKind,
    pub accelerator: Accelerator,
    pub state: LeaseState,
    pub rate_max_mcu_h: MilliCu,
    pub reserved_mcu: MilliCu,
    pub ttl_s: Seconds,
    pub tail_s: Seconds,
    pub created_wall_s: i64,
    pub release_confirmed_wall_s: Option<i64>,
    pub job_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerBudgetView {
    pub owner_id: String,
    pub colab_used_mcu: MilliCu,
    #[serde(default)]
    pub colab_reserved_mcu: MilliCu,
    #[serde(default)]
    pub colab_remaining_mcu: MilliCu,
    pub colab_limit_mcu: MilliCu,
    pub gcp_used_uusd: MicroUsd,
    pub gcp_limit_uusd: MicroUsd,
    pub flow_video_used: FlowCredits,
    pub flow_video_limit: FlowCredits,
    pub flow_music_used: FlowCredits,
    pub flow_music_limit: FlowCredits,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateRecordView {
    pub gate_id: String,
    pub gate_seq: i64,
    pub status: GateStatus,
    pub evidence_summary: String,
    pub detail: String,
    pub verified_wall_s: Option<i64>,
    pub age_label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchReceiptView {
    pub receipt_id: String,
    pub model_rev: String,
    pub experiment: String,
    pub kl_divergence: f64,
    pub ppl_delta_pct: f64,
    pub delta_nll: f64,
    pub tier4_passed: u32,
    pub tier4_total: u32,
    pub verdict: BenchVerdict,
    pub created_wall_s: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorCheckView {
    pub check_id: String,
    pub category: String,
    pub ok: bool,
    pub summary: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    pub checked_wall_s: i64,
    pub all_passed: bool,
    pub mac_loopback_ok: bool,
    pub checks: Vec<DoctorCheckView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxItemView {
    pub outbox_id: i64,
    pub lease_id: String,
    pub effect_kind: String,
    pub status: String,
    pub attempts: i64,
    pub created_wall_s: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEventView {
    pub event_id: i64,
    pub wall_s: i64,
    pub summary: String,
    pub severity: String,
}

/// Versioned read-only search hit returned by `t3code-voice` / `rag.db` (Rev 2.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHitView {
    pub hit_id: String,
    pub source_repo: String,
    pub title: String,
    pub snippet: String,
    pub rrf_score: f64,
    pub tier: DataTier,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettlementStatusView {
    pub label: String,
    pub cooldown_remaining_s: Option<u64>,
    pub awaiting_balance_refresh: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowanceSummaryView {
    /// False for the initial allowance and for older snapshots without evidence.
    #[serde(default)]
    pub colab_balance_recorded: bool,
    pub colab_available_mcu: MilliCu,
    pub colab_active_cap_mcu: MilliCu,
    pub colab_floor_mcu: MilliCu,
    pub colab_day83_unlocked: bool,
    pub oldest_tranche_age_days: u16,
    pub gcp_spent_uusd: MicroUsd,
    pub gcp_active_cap_uusd: MicroUsd,
    pub gcp_hourly_uusd: MicroUsd,
    pub gcp_hourly_stop_uusd: MicroUsd,
    pub flow_video_used: FlowCredits,
    pub flow_video_cap: FlowCredits,
    pub flow_music_used: FlowCredits,
    pub flow_music_cap: FlowCredits,
    pub coding_window_label: String,
    pub jules_deadline_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgyQuotaBucketView {
    pub id: String,
    pub group: String,
    pub window: String,
    pub remaining_pct: u8,
    pub reset_iso: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgyQuotaView {
    pub observed_wall_s: Option<i64>,
    pub cli_version: String,
    pub ok: bool,
    pub summary_label: String,
    pub buckets: Vec<AgyQuotaBucketView>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcpServiceSpendView {
    pub service_name: String,
    pub project_id: String,
    pub gross_uusd: MicroUsd,
    pub credits_uusd: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcpBillingView {
    pub observed_wall_s: Option<i64>,
    pub invoice_month: String,
    pub latest_export_time: Option<String>,
    pub gross_uusd: MicroUsd,
    pub credits_uusd: i64,
    pub net_uusd: i64,
    pub hourly_gross_uusd: MicroUsd,
    pub source_label: String,
    pub top_services: Vec<GcpServiceSpendView>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveServiceProbeView {
    pub service_id: String,
    pub label: String,
    pub endpoint: String,
    pub ok: bool,
    pub status_text: String,
    pub detail: String,
    pub latency_ms: Option<u32>,
    pub checked_wall_s: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColabAuth {
    Oauth,
    Adc,
    Invalid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColabIssue {
    CliMissing,
    CliUnsupported,
    Configuration,
    CredentialsMissing,
    CredentialStore,
    Rejected,
    Permission,
    Network,
    Timeout,
    Identity,
    InvalidReading,
    Storage,
    ServiceDisabled,
    ProjectUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColabStage {
    Cli,
    Credentials,
    Identity,
    Usage,
    Ledger,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountReading {
    pub observed_wall_s: i64,
    pub balance_mcu: MilliCu,
    pub rate_mcu_h: MilliCu,
    pub active_assignments: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalRuntime {
    pub name: String,
    pub hardware: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColabInventory {
    pub tier: Option<String>,
    pub subscription_error: Option<ColabIssue>,
    pub runtimes: Option<Vec<ExternalRuntime>>,
    pub runtimes_error: Option<ColabIssue>,
    pub eligible: Option<Vec<String>>,
    pub eligibility_error: Option<ColabIssue>,
}

/// One check uses one credential source and one Google subject. Never store raw responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColabCheck {
    pub checked_wall_s: i64,
    pub auth: ColabAuth,
    pub account_id: Option<String>,
    pub stage: ColabStage,
    pub issue: Option<ColabIssue>,
    pub reading: Option<AccountReading>,
    pub inventory: ColabInventory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualBalance {
    pub balance_mcu: MilliCu,
    pub observed_wall_s: i64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColabMonitor {
    pub check: Option<ColabCheck>,
    pub history_account_id: Option<String>,
    pub history: Vec<AccountReading>,
    pub manual: Option<ManualBalance>,
    pub stale: bool,
    pub storage_error: bool,
    pub max_age_s: u64,
    pub estimated_minutes: Option<i64>,
    pub local_reserved_mcu: MilliCu,
    pub pending_mcu: MilliCu,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColabApiStatusView {
    pub project_id: String,
    pub colaboratory_enabled: bool,
    pub notebook_enabled: bool,
    pub billing_budgets_enabled: bool,
    pub colab_cli_installed: bool,
    pub checked_wall_s: Option<i64>,
    pub summary: String,
    #[serde(default)]
    pub live_rate_mcu_h: Option<MilliCu>,
    #[serde(default)]
    pub active_assignments: Option<u32>,
    #[serde(default)]
    pub monitor: Option<Box<ColabMonitor>>,
}

/// Configured Google AI Ultra subscription profile (e.g., Personal / PER, LSC / LSC).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountProfileView {
    pub profile_id: String,
    pub alias: String,
    pub short_code: String,
    pub display_order: u32,
    pub enabled: bool,
    pub colab_auth: ColabAuth,
    pub keychain_service: String,
    pub keychain_account: String,
    pub gcp_project_id: Option<String>,
    pub bq_billing_table: Option<String>,
    pub gcloud_config: Option<String>,
    pub adc_credentials_path: Option<String>,
    pub verified_subject_id: Option<String>,
}

/// Per-account Antigravity (`agy`) quota reading: live for the active CLI account,
/// timestamped cached snapshot for inactive accounts (Decision 3A).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountAgyStatusView {
    pub is_active_cli_account: bool,
    pub observed_wall_s: Option<i64>,
    pub quota: Option<AgyQuotaView>,
}

/// Independent per-account telemetry, safety floors, and gate unlock status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountSnapshotView {
    pub profile: AccountProfileView,
    /// Non-None if this profile's verified Google subject matches an earlier enabled profile.
    pub duplicate_of_profile_id: Option<String>,
    pub colab_balance_recorded: bool,
    pub colab_available_mcu: MilliCu,
    pub colab_floor_mcu: MilliCu,
    pub combined_rate_mcu_h: MilliCu,
    pub max_combined_rate_mcu_h: MilliCu,
    pub active_lease_count: u32,
    pub reconciliation_pending: bool,
    pub gcp_spent_uusd: MicroUsd,
    pub gcp_active_cap_uusd: MicroUsd,
    pub gcp_hourly_uusd: MicroUsd,
    pub flow_video_cap: FlowCredits,
    pub flow_music_cap: FlowCredits,
    pub g1_passed: bool,
    pub g11_passed: bool,
    pub monitor: Option<Box<ColabMonitor>>,
    pub gcp_billing: Option<GcpBillingView>,
    pub colab_api: Option<ColabApiStatusView>,
    pub agy: Option<AccountAgyStatusView>,
}

/// Immutable UI snapshot published over `tokio::sync::watch` (TUI never queries SQL directly).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CockpitSnapshot {
    pub protocol_version: u32,
    pub snapshot_seq: u64,
    pub captured_wall_s: i64,
    pub ledger_age_s: u64,
    pub daemon_connected: bool,
    pub reconciliation_pending: bool,
    pub admission_state: AdmissionBannerState,
    pub admission_reason: String,
    pub mac_binding_status: String,
    pub colab_socket_evidence: SocketEvidenceState,
    pub colab_socket_detail: String,
    pub active_leases: Vec<LeaseView>,
    pub combined_rate_mcu_h: MilliCu,
    pub max_combined_rate_mcu_h: MilliCu,
    pub outbox_pending: Vec<OutboxItemView>,
    pub settlement: SettlementStatusView,
    pub allowances: AllowanceSummaryView,
    pub owners: Vec<OwnerBudgetView>,
    pub gates: Vec<GateRecordView>,
    pub bench_receipts: Vec<BenchReceiptView>,
    pub doctor: DoctorReport,
    pub recent_events: Vec<AuditEventView>,
    pub search_results: Vec<SearchHitView>,
    pub search_query: String,
    pub diagnostics_latency_ms_tenths: u32,
    #[serde(default)]
    pub agy_quota: Option<AgyQuotaView>,
    #[serde(default)]
    pub gcp_billing: Option<GcpBillingView>,
    #[serde(default)]
    pub local_services: Vec<LiveServiceProbeView>,
    #[serde(default)]
    pub colab_api: Option<ColabApiStatusView>,
    #[serde(default)]
    pub accounts: Vec<AccountSnapshotView>,
    // Release 2.0 (v4) views. They come after the v3 fields, because postcard is positional.
    /// Every lease that is not terminal, including hardware that v3 cannot name.
    #[serde(default)]
    pub runtime_leases: Vec<RuntimeLeaseV4View>,
    #[serde(default)]
    pub stop_timelines: Vec<StopTimelineView>,
    #[serde(default)]
    pub settlements: Vec<SettlementRecordView>,
    #[serde(default)]
    pub owner_monthly_usage: Vec<OwnerMonthlyUsageView>,
    #[serde(default)]
    pub hardware_catalog: Vec<HardwareCatalogItemView>,
    #[serde(default)]
    pub pending_approvals: Vec<ApprovalSummaryView>,
    /// A stop that the daemon cannot confirm, or an account that it cannot read.
    #[serde(default)]
    pub stop_worker_alert: Option<String>,
}

impl AccountSnapshotView {
    /// The reading of the latest check, if the monitor is current and the check had no issue.
    pub(crate) fn current_reading(&self) -> Option<&AccountReading> {
        let monitor = self.monitor.as_ref()?;
        if monitor.stale || monitor.storage_error {
            return None;
        }
        let check = monitor.check.as_ref()?;
        if check.issue.is_some() {
            return None;
        }
        check.reading.as_ref()
    }

    /// Time of the current reading, else of the newest reading in the history.
    pub(crate) fn newest_observation_wall_s(&self) -> Option<i64> {
        self.current_reading()
            .or_else(|| self.monitor.as_ref()?.history.first())
            .map(|r| r.observed_wall_s)
    }
}

impl CockpitSnapshot {
    /// `ledger_age_s`, or `None` if no reading supports it.
    ///
    /// The ledger takes the age from the history of the `per` account, else of the first account.
    /// Without history it stores `0`, which does not mean "fresh".
    pub fn known_ledger_age_s(&self) -> Option<u64> {
        let primary = self
            .accounts
            .iter()
            .find(|a| a.profile.profile_id == DEFAULT_PROFILE_ID)
            .or_else(|| self.accounts.first())?;
        let history = &primary.monitor.as_ref()?.history;
        (!history.is_empty()).then_some(self.ledger_age_s)
    }
}

/// Explicit kill-switch lifecycle outcomes (Astral TUI ergonomics spec).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KillOutcome {
    RequestNotDelivered,
    StopRequested,
    RuntimeStatusUnknown,
    ReleaseConfirmed,
    SettlementPending,
    Settled,
}

impl KillOutcome {
    pub const fn label(self) -> &'static str {
        match self {
            Self::RequestNotDelivered => "Request not delivered",
            Self::StopRequested => "Stop requested",
            Self::RuntimeStatusUnknown => "Runtime status unknown",
            Self::ReleaseConfirmed => "Release confirmed",
            Self::SettlementPending => "Settlement pending",
            Self::Settled => "Settled",
        }
    }
}

/// Operator / client requests sent over private Unix-domain socket IPC to the single-writer daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcEnvelope {
    pub protocol_version: u32,
    pub idempotency_key: String,
    pub caller: String,
    pub request: IpcRequest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum IpcRequest {
    Ping,
    GetSnapshot,
    RequestLease {
        #[serde(default)]
        account_id: Option<String>,
        owner_id: String,
        accelerator: Accelerator,
        ttl_s: Seconds,
        tail_s: Option<Seconds>,
        job_label: String,
        replacing_lease_id: Option<String>,
    },
    RequestStop {
        lease_id: Option<String>, // None = stop all active leases (X-Ultra-Kill)
        reason: String,
    },
    /// The TUI must send a nonempty list. Older daemons reject unknown variants.
    StopTargets {
        lease_ids: Vec<String>,
        reason: String,
    },
    ConfirmRelease {
        lease_id: String,
        confirmed_wall_s: i64,
    },
    FinalizeSettlement {
        lease_id: String,
    },
    ClearReconciliation {
        note: String,
    },
    RecordBalanceRefresh {
        #[serde(default)]
        account_id: Option<String>,
        balance_mcu: MilliCu,
        observed_wall_s: i64,
        oldest_tranche_age_days: u16,
    },
    RecordGate {
        gate_id: String,
        status: GateStatus,
        evidence_summary: String,
        detail: String,
    },
    TriggerReconcile,
    RunDoctor,
    SyncTelemetry,
    SyncTelemetryWait,
    RunLocalProbes,
    Subscribe {
        since_seq: u64,
    },
    Search {
        query: String,
        limit: usize,
    },
    RecordFlowUsage {
        owner_id: String,
        video_delta: i64,
        music_delta: i64,
        note: String,
    },
    RecordGcpSpend {
        #[serde(default)]
        account_id: Option<String>,
        owner_id: String,
        project_id: String,
        route: String,
        cost_uusd: MicroUsd,
    },
    RefreshColab,
    RefreshColabAccount {
        profile_id: String,
    },
    UpsertAccount {
        profile_id: String,
        alias: String,
        short_code: String,
        colab_auth: ColabAuth,
        keychain_service: String,
        keychain_account: String,
        gcp_project_id: Option<String>,
        bq_billing_table: Option<String>,
        gcloud_config: Option<String>,
        adc_credentials_path: Option<String>,
        enabled: bool,
    },
    SetActiveAgyAccount {
        profile_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcResponse {
    pub protocol_version: u32,
    pub ok: bool,
    pub idempotency_key: String,
    pub payload: IpcPayload,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum IpcPayload {
    Pong {
        daemon_pid: u32,
        ledger_version: i64,
    },
    Snapshot(Arc<CockpitSnapshot>),
    LeaseAdmitted {
        lease_id: String,
        decision: AdmissionDecision,
    },
    LeaseRejected {
        decision: AdmissionDecision,
    },
    StopAccepted {
        outcome: KillOutcome,
        affected_lease_ids: Vec<String>,
        outbox_ids: Vec<i64>,
    },
    SearchResults(Vec<SearchHitView>),
    Ack {
        message: String,
    },
    Error {
        code: String,
        message: String,
    },
}
