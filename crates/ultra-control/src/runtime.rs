//! Exclusive single-writer daemon actor loop on a pinned OS thread (`ultra-ledger-writer`),
//! priority shutdown preemption, lock-free `ArcSwap<SnapshotBundle>` read plane, the IPC v4
//! dispatcher and, for in-memory tests only, simulated v3 outbox and settlement events.
//!
//! The v4 workers change the ledger through short jobs that run on the writer thread. No job
//! makes a provider call.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arc_swap::ArcSwap;
use bytes::Bytes;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use ultra_contract::shm::StatusShmWriter;
use ultra_contract::{
    AccountAgyStatusView, AccountProfileView, AgyQuotaView, ApprovalKind, ApprovalSummaryView,
    CockpitSnapshot, ColabApiStatusView, DEFAULT_PROFILE_ID, DoctorReport, GateStatus,
    GcpBillingView, IpcEnvelope, IpcPayload, IpcRequest, IpcResponse, IpcTier, KillOutcome,
    LeaseView, LiveServiceProbeView, PROTOCOL_VERSION, PROTOCOL_VERSION_V4, PublicIpcEnvelope,
    PublicIpcPayload, PublicIpcRequest, PublicIpcResponse, PublicLeaseView, PublicSnapshot,
    RuntimeLeaseRequest, SearchHitView, encode_postcard_frame,
};
use ultra_domain::{
    Accelerator, AdmissionPolicy, DataTier, LaneKind, LeaseState, MilliCu, Provenance, Seconds,
    SleepPolicy, WorkloadProfile,
};
use ultra_engine::{
    ClockSample, CockpitEngine, EngineError, HostMacClock, SleepDetection, SystemClockSource,
    read_host_clock,
};
use ultra_gates::probes::{probe_g9_zstd, probe_g10_sqlite_vec};
use ultra_gates::run_host_doctor;
use ultra_provider::CalibrationProgram;
use ultra_store::{
    CALIBRATION_MAX_RESERVATION_MCU, CALIBRATION_MAX_TTL_S, InMemoryTelemetry, LedgerKind,
    LedgerWriter, NewApproval, OutboxStatus, PendingOutboxItem, ProfileReconcile,
    RuntimeAdmissionOutcome, RuntimeAdmissionRequest, StopRecord, StoreError, search_rag_db,
};

use crate::attach::{AttachError, AttachProxyRegistry, WeakProxyRegistry};
use crate::orchestrator::{LeaseGateRow, ProviderRuntime, observe_profile, record_account_read};

const SHUTTING_DOWN: &str = "The daemon is shutting down. Try again after it starts.";

/// Immutable, pre-serialized snapshot bundle swapped atomically for lock-free readers.
#[derive(Debug, Clone)]
pub struct SnapshotBundle {
    pub snapshot: Arc<CockpitSnapshot>,
    snapshot_json: OnceLock<Bytes>,
    pub ipc_snapshot_postcard: Bytes,
    pub etag: String,
    daemon_instance_id: u64,
}

impl SnapshotBundle {
    fn from_snapshot(snap: CockpitSnapshot, daemon_instance_id: u64) -> Arc<Self> {
        let etag = format!("\"seq-{}\"", snap.snapshot_seq);
        let snap_arc = Arc::new(snap);
        let resp = IpcResponse {
            protocol_version: PROTOCOL_VERSION,
            ok: true,
            idempotency_key: String::new(),
            payload: IpcPayload::Snapshot(snap_arc.clone()),
        };
        let postcard_vec = encode_postcard_frame(&resp).unwrap_or_default();
        Arc::new(Self {
            snapshot: snap_arc,
            snapshot_json: OnceLock::new(),
            ipc_snapshot_postcard: Bytes::from(postcard_vec),
            etag,
            daemon_instance_id,
        })
    }

    /// The allowlisted view. It is the only form of a snapshot that leaves over loopback HTTP,
    /// which does not authenticate its caller.
    pub fn public_snapshot_v4(&self) -> PublicSnapshot {
        let mut public = PublicSnapshot::from_cockpit_snapshot(
            &self.snapshot,
            self.daemon_instance_id,
            self.snapshot.known_ledger_age_s(),
        );
        // A v6 ledger lists every open lease in `runtime_leases`, also hardware that v3 cannot
        // name. Copy the allowlisted fields by name.
        if !self.snapshot.runtime_leases.is_empty() {
            public.active_leases = self
                .snapshot
                .runtime_leases
                .iter()
                .map(|lease| PublicLeaseView {
                    lease_id: lease.lease_id.clone(),
                    profile_id: lease.profile_id.clone(),
                    owner_id: lease.owner_id.clone(),
                    lane: lease.lane,
                    hardware_key: lease.hardware_key.clone(),
                    state: lease.state,
                    rate_max_mcu_h: lease.rate_max_mcu_h,
                    reserved_mcu: lease.reserved_mcu,
                    ttl_s: lease.ttl_s,
                    tail_s: lease.tail_s,
                    created_wall_s: lease.created_wall_s,
                    release_confirmed_wall_s: lease.release_confirmed_wall_s,
                })
                .collect();
        }
        public
    }

    pub fn snapshot_json(&self) -> &Bytes {
        self.snapshot_json.get_or_init(|| {
            Bytes::from(
                serde_json::to_vec(&self.public_snapshot_v4()).unwrap_or_else(|_| b"{}".to_vec()),
            )
        })
    }
}

/// Typed telemetry update payload so daemon memory never round-trips through JSON strings.
#[derive(Debug, Clone)]
pub enum TypedTelemetry {
    AgyQuota {
        view: AgyQuotaView,
        account_email_hash: Option<String>,
    },
    GcpBilling(GcpBillingView),
    LocalServices(Vec<LiveServiceProbeView>),
    ColabApi(ColabApiStatusView),
    AccountGcpBilling {
        profile_id: String,
        view: GcpBillingView,
    },
    AccountColabApi {
        profile_id: String,
        view: ColabApiStatusView,
    },
    RawJson {
        source_key: String,
        payload_json: String,
    },
}

impl TypedTelemetry {
    fn source_key(&self) -> &str {
        match self {
            Self::AgyQuota { .. } => "agy_quota",
            Self::GcpBilling(_) | Self::AccountGcpBilling { .. } => "gcp_billing",
            Self::LocalServices(_) => "local_services",
            Self::ColabApi(_) | Self::AccountColabApi { .. } => "colab_api",
            Self::RawJson { source_key, .. } => source_key.as_str(),
        }
    }

    fn account_profile_id(&self) -> Option<&str> {
        match self {
            Self::AccountGcpBilling { profile_id, .. }
            | Self::AccountColabApi { profile_id, .. } => Some(profile_id.as_str()),
            _ => None,
        }
    }

    fn apply_to_memory(&self, mem: &mut InMemoryTelemetry) {
        match self {
            Self::AgyQuota { view, .. } => mem.agy_quota = Some(view.clone()),
            Self::GcpBilling(v) => {
                mem.gcp_billing = Some(v.clone());
                mem.account_gcp_billing
                    .insert(DEFAULT_PROFILE_ID.to_string(), v.clone());
            }
            Self::LocalServices(v) => mem.local_services = v.clone(),
            Self::ColabApi(v) => {
                mem.colab_api = Some(v.clone());
                mem.account_colab_api
                    .insert(DEFAULT_PROFILE_ID.to_string(), v.clone());
            }
            Self::AccountGcpBilling { profile_id, view } => {
                mem.account_gcp_billing
                    .insert(profile_id.clone(), view.clone());
                if profile_id == DEFAULT_PROFILE_ID {
                    mem.gcp_billing = Some(view.clone());
                }
            }
            Self::AccountColabApi { profile_id, view } => {
                mem.account_colab_api
                    .insert(profile_id.clone(), view.clone());
                if profile_id == DEFAULT_PROFILE_ID {
                    mem.colab_api = Some(view.clone());
                }
            }
            Self::RawJson {
                source_key,
                payload_json,
            } => match source_key.as_str() {
                "agy_quota" => {
                    if let Ok(v) = serde_json::from_str::<AgyQuotaView>(payload_json) {
                        mem.agy_quota = Some(v);
                    }
                }
                "gcp_billing" => {
                    if let Ok(v) = serde_json::from_str::<GcpBillingView>(payload_json) {
                        mem.gcp_billing = Some(v.clone());
                        mem.account_gcp_billing
                            .insert(DEFAULT_PROFILE_ID.to_string(), v);
                    }
                }
                "local_services" => {
                    if let Ok(v) = serde_json::from_str::<Vec<LiveServiceProbeView>>(payload_json) {
                        mem.local_services = v;
                    }
                }
                "colab_api" => {
                    if let Ok(v) = serde_json::from_str::<ColabApiStatusView>(payload_json) {
                        mem.colab_api = Some(v.clone());
                        mem.account_colab_api
                            .insert(DEFAULT_PROFILE_ID.to_string(), v);
                    }
                }
                _ => {}
            },
        }
    }
}

struct TelemetryMsg {
    payload: TypedTelemetry,
    observed_wall_s: i64,
    ok: bool,
    payload_json: String,
    audit_note: Option<String>,
    reply: oneshot::Sender<()>,
}

/// One piece of ledger work. It returns the reply, which runs after the new snapshot is out.
type LedgerJob = Box<dyn FnOnce(&mut LedgerWriter) -> Box<dyn FnOnce() + Send> + Send>;

enum ActorMsg {
    Ledger {
        publish: bool,
        job: LedgerJob,
    },
    /// The last job of the writer thread. It counts the open work, then closes the ledger.
    Shutdown {
        reply: oneshot::Sender<Option<usize>>,
    },
    Command {
        envelope: IpcEnvelope,
        reply: oneshot::Sender<IpcResponse>,
    },
    ClockTick {
        reply: oneshot::Sender<Result<SleepDetection, String>>,
    },
    ApplyTelemetry(TelemetryMsg),
    /// One account check, with what else a successful read showed. The reply is `None` if the
    /// ledger refused it, else whether a removed runtime appeared again.
    ColabCheck {
        profile_id: String,
        check: Box<ultra_contract::ColabCheck>,
        reconcile: Option<Box<ProfileReconcile>>,
        reply: oneshot::Sender<Option<bool>>,
    },
    UpdateDoctor {
        report: DoctorReport,
        reply: oneshot::Sender<()>,
    },
    QueryOutbox {
        limit: usize,
        reply: oneshot::Sender<Vec<PendingOutboxItem>>,
    },
    MarkOutbox {
        outbox_id: i64,
        status: OutboxStatus,
        reply: oneshot::Sender<()>,
    },
    QuerySettling {
        reply: oneshot::Sender<Vec<(String, i64)>>,
    },
    FinalizeReadySettlements {
        reply: oneshot::Sender<Vec<String>>,
    },
}

/// The last sleep or reboot that a clock tick found. Only the tick that finds it raises the
/// generation, so each reader can act on each interruption exactly one time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeState {
    pub generation: u64,
    pub wall_s: i64,
    pub detection: SleepDetection,
}

#[derive(Clone)]
pub struct DaemonHandle {
    priority_tx: mpsc::UnboundedSender<ActorMsg>,
    normal_tx: mpsc::Sender<ActorMsg>,
    latest_bundle: Arc<ArcSwap<SnapshotBundle>>,
    snapshot_rx: watch::Receiver<CockpitSnapshot>,
    seq_tx: watch::Sender<u64>,
    sync_notify: Arc<Notify>,
    sync_gen_tx: watch::Sender<u64>,
    outbox_notify: Arc<Notify>,
    settlement_notify: Arc<Notify>,
    schema_version: i64,
    ledger_kind: LedgerKind,
    cooldown_s: u64,
    policy: AdmissionPolicy,
    clock: Arc<dyn SystemClockSource>,
    provider: Option<Arc<ProviderRuntime>>,
    daemon_instance_id: u64,
    stop_notify: Arc<Notify>,
    orchestrator_notify: Arc<Notify>,
    gce_notify: Arc<Notify>,
    gce_stop_notify: Arc<Notify>,
    gce_workers_ready: Arc<AtomicBool>,
    attach_proxies: AttachProxyRegistry,
    /// The same sessions, without keeping them alive. A proxy session holds this.
    proxy_revoker: WeakProxyRegistry,
    /// One lock for each account profile, held over one account read and its write.
    observation_locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    /// True from the start of shutdown. It ends the requests that only wait.
    closing: watch::Sender<bool>,
    wake: watch::Sender<WakeState>,
    /// Set at shutdown. The writer thread reads it inside each job that adds a lease.
    admissions_closed: Arc<AtomicBool>,
    /// Leases that got a stop since the stop worker last looked.
    new_stops: Arc<Mutex<HashSet<String>>>,
}

/// What the v4 runtime control needs from its surroundings.
#[derive(Clone)]
pub struct RuntimeServices {
    pub clock: Arc<dyn SystemClockSource>,
    /// `None` when provider access is off. Requests that need the provider are then refused,
    /// and stops are recorded but not sent.
    pub provider: Option<Arc<ProviderRuntime>>,
}

/// A refusal of one v4 request.
struct V4Error {
    code: &'static str,
    message: String,
}

impl V4Error {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<AttachError> for V4Error {
    fn from(error: AttachError) -> Self {
        let code = match &error {
            AttachError::Disabled => "runtime_disabled",
            AttachError::Rejected(_) | AttachError::ImageChanged => "rejected",
            AttachError::Ledger(_) => "ledger_error",
            AttachError::Session(_) | AttachError::Provider(_) | AttachError::Listen(_) => {
                "connect_failed"
            }
        };
        match error {
            AttachError::Ledger(error) => error.into(),
            other => Self::new(code, other.to_string()),
        }
    }
}

impl From<StoreError> for V4Error {
    fn from(error: StoreError) -> Self {
        let code = match error {
            StoreError::IdempotencyConflict(_) => "idempotency_conflict",
            StoreError::Domain(_) | StoreError::LeaseNotFound(_) | StoreError::OwnerNotFound(_) => {
                "rejected"
            }
            _ => "ledger_error",
        };
        Self::new(code, error.to_string())
    }
}

fn stopped() -> StoreError {
    StoreError::Domain("the daemon stopped".into())
}

/// Leases that are not released and not void. A released lease whose removed runtime appeared
/// again counts until that runtime is deleted.
fn open_work(writer: &LedgerWriter) -> Result<usize, StoreError> {
    let mut open: HashSet<String> = writer
        .runtime_leases()?
        .into_iter()
        .map(|lease| lease.lease_id)
        .collect();
    open.extend(
        writer
            .pending_stop_effects()?
            .into_iter()
            .filter(|effect| effect.reappeared)
            .map(|effect| effect.lease_id),
    );
    let gce_open = writer.open_gce_work_count()?;
    Ok(open.len() + gce_open)
}

fn now_wall_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Everything that a new snapshot goes to.
struct Publisher {
    latest_bundle: Arc<ArcSwap<SnapshotBundle>>,
    snapshot_tx: watch::Sender<CockpitSnapshot>,
    seq_tx: watch::Sender<u64>,
    shm: Option<StatusShmWriter>,
    daemon_instance_id: u64,
    /// Runtime control is on, but the daemon may not call the provider, so no stop is sent.
    stops_paused: bool,
}

/// The status page only counts the leases. Count also those that v3 cannot name.
fn publish_status_page(shm: &StatusShmWriter, snap: &CockpitSnapshot) {
    if snap.runtime_leases.len() <= snap.active_leases.len() {
        shm.publish(snap);
        return;
    }
    let mut view = snap.clone();
    view.active_leases.resize(
        snap.runtime_leases.len(),
        LeaseView {
            lease_id: String::new(),
            account_id: String::new(),
            owner_id: String::new(),
            lane: LaneKind::Gpu,
            accelerator: Accelerator::L4Ada,
            state: LeaseState::Unknown,
            rate_max_mcu_h: MilliCu::ZERO,
            reserved_mcu: MilliCu::ZERO,
            ttl_s: Seconds(0),
            tail_s: Seconds(0),
            created_wall_s: 0,
            release_confirmed_wall_s: None,
            job_label: String::new(),
        },
    );
    shm.publish(&view);
}

impl Publisher {
    fn publish(
        &self,
        engine: &mut CockpitEngine,
        now_wall_s: i64,
        doctor: &DoctorReport,
        telemetry: &InMemoryTelemetry,
    ) {
        let captured =
            engine.capture_snapshot_with_telemetry(now_wall_s, true, doctor.clone(), telemetry);
        let mut snap = match captured {
            Ok(snap) => snap,
            Err(error) => {
                tracing::error!(%error, "cannot capture a snapshot");
                return;
            }
        };
        if self.stops_paused
            && snap
                .runtime_leases
                .iter()
                .any(|l| l.stop_requested_wall_s.is_some())
        {
            snap.stop_worker_alert = Some(
                "A stop is recorded but not sent: provider access is off. \
                 Check the runtime in Google Colab."
                    .into(),
            );
        }
        let seq = snap.snapshot_seq;
        if let Some(shm) = &self.shm {
            publish_status_page(shm, &snap);
        }
        self.latest_bundle.store(SnapshotBundle::from_snapshot(
            snap.clone(),
            self.daemon_instance_id,
        ));
        let _ = self.snapshot_tx.send(snap);
        let _ = self.seq_tx.send(seq);
    }
}

impl DaemonHandle {
    pub fn spawn(engine: CockpitEngine) -> Result<Self, EngineError> {
        Self::spawn_with_shm(engine, None)
    }

    /// Only test/benchmark engines with no persistent ledger can execute simulated effects.
    pub fn spawn_simulation(mut engine: CockpitEngine) -> Result<Self, EngineError> {
        if engine.writer_mut().path().is_some() {
            return Err(
                StoreError::Domain("Simulation requires an in-memory ledger".into()).into(),
            );
        }
        Self::start(engine, None, true, None)
    }

    pub fn spawn_with_shm(
        engine: CockpitEngine,
        shm_path: Option<&Path>,
    ) -> Result<Self, EngineError> {
        Self::start(engine, shm_path, false, None)
    }

    /// A daemon with v4 runtime control. It takes its time and its provider from `services`.
    pub fn spawn_runtime(
        engine: CockpitEngine,
        services: RuntimeServices,
        shm_path: Option<&Path>,
    ) -> Result<Self, EngineError> {
        Self::start(engine, shm_path, false, Some(services))
    }

    fn start(
        mut engine: CockpitEngine,
        shm_path: Option<&Path>,
        simulation: bool,
        services: Option<RuntimeServices>,
    ) -> Result<Self, EngineError> {
        let runtime_services = services.is_some();
        let (clock, provider) = match services {
            Some(services) => (services.clock, services.provider),
            None => (Arc::new(HostMacClock) as Arc<dyn SystemClockSource>, None),
        };
        let shm_writer = match shm_path {
            Some(p) => Some(
                StatusShmWriter::open_or_create(p)
                    .map_err(|e| EngineError::Store(StoreError::Io(e)))?,
            ),
            None => None,
        };
        let daemon_instance_id = shm_writer.as_ref().map_or_else(
            // Without a status page, any non-zero random number names this instance.
            || (uuid::Uuid::new_v4().as_u128() as u64) | 1,
            StatusShmWriter::daemon_instance_id,
        );
        let initial_clock = clock.sample();
        let initial_doctor = DoctorReport {
            checked_wall_s: initial_clock.wall_s,
            all_passed: true,
            mac_loopback_ok: true,
            checks: Vec::new(),
        };
        let _ = engine.reaper_clock_tick(&initial_clock, 5);
        let initial_snap =
            engine.capture_snapshot(initial_clock.wall_s, false, initial_doctor.clone())?;
        let mut initial_telemetry = InMemoryTelemetry {
            agy_quota: initial_snap.agy_quota.clone(),
            gcp_billing: initial_snap.gcp_billing.clone(),
            local_services: initial_snap.local_services.clone(),
            colab_api: initial_snap.colab_api.clone(),
            colab_verified: false,
            colab_storage_error: false,
            ..Default::default()
        };
        for acct in &initial_snap.accounts {
            if let Some(ref b) = acct.gcp_billing {
                initial_telemetry
                    .account_gcp_billing
                    .insert(acct.profile.profile_id.clone(), b.clone());
            }
            if let Some(ref api) = acct.colab_api {
                initial_telemetry
                    .account_colab_api
                    .insert(acct.profile.profile_id.clone(), api.clone());
            }
            if let Some(ref agy) = acct.agy {
                if agy.is_active_cli_account {
                    initial_telemetry.active_agy_profile_id = Some(acct.profile.profile_id.clone());
                }
                initial_telemetry
                    .account_agy_cache
                    .insert(acct.profile.profile_id.clone(), agy.clone());
            }
        }
        if let Ok((active_pid, agy_map)) = engine.read_account_agy_cache() {
            initial_telemetry.active_agy_profile_id = active_pid;
            initial_telemetry.account_agy_cache = agy_map;
            initial_telemetry.account_agy_synced = true;
        }
        let initial_snap = engine.capture_snapshot_with_telemetry(
            initial_clock.wall_s,
            true,
            initial_doctor.clone(),
            &initial_telemetry,
        )?;
        if let Some(ref s) = shm_writer {
            publish_status_page(s, &initial_snap);
        }
        let initial_seq = initial_snap.snapshot_seq;
        let schema_version = engine.schema_version();
        let ledger_kind = engine.writer_mut().ledger_kind();
        let cooldown_s = engine.policy().settle_cooldown_s.0;
        let policy = *engine.policy();

        let latest_bundle = Arc::new(ArcSwap::from(SnapshotBundle::from_snapshot(
            initial_snap.clone(),
            daemon_instance_id,
        )));
        let (snapshot_tx, snapshot_rx) = watch::channel(initial_snap);
        let (seq_tx, _seq_rx) = watch::channel(initial_seq);
        let (priority_tx, mut priority_rx) = mpsc::unbounded_channel::<ActorMsg>();
        let (normal_tx, mut normal_rx) = mpsc::channel::<ActorMsg>(128);
        let sync_notify = Arc::new(Notify::new());
        let (sync_gen_tx, _sync_gen_rx) = watch::channel(0u64);
        let outbox_notify = Arc::new(Notify::new());
        let settlement_notify = Arc::new(Notify::new());

        let publisher = Publisher {
            latest_bundle: latest_bundle.clone(),
            snapshot_tx: snapshot_tx.clone(),
            seq_tx: seq_tx.clone(),
            shm: shm_writer,
            daemon_instance_id,
            stops_paused: runtime_services && provider.is_none(),
        };
        let writer_clock = clock.clone();
        let (wake, _) = watch::channel(WakeState {
            generation: 0,
            wall_s: initial_clock.wall_s,
            detection: SleepDetection::FirstSample,
        });
        let writer_wake = wake.clone();
        let admissions_closed = Arc::new(AtomicBool::new(false));
        let writer_admissions_closed = admissions_closed.clone();
        let writer_outbox_notify = outbox_notify.clone();
        let writer_settlement_notify = settlement_notify.clone();

        std::thread::Builder::new()
            .name("ultra-ledger-writer".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                else {
                    return;
                };
                rt.block_on(async move {
                    let mut cached_doctor = initial_doctor;
                    let mut telemetry = initial_telemetry;
                    let mut last_agy_sample: Option<(i64, bool, String, Option<String>)> = None;
                    let mut staged_msg: Option<ActorMsg> = None;
                    let mut shutdown_reply = None;

                    loop {
                        let msg = if let Some(pending) = staged_msg.take() {
                            if let Ok(prio) = priority_rx.try_recv() {
                                staged_msg = Some(pending);
                                prio
                            } else {
                                pending
                            }
                        } else {
                            tokio::select! {
                                biased;
                                Some(m) = priority_rx.recv() => m,
                                Some(m) = normal_rx.recv() => m,
                                else => break,
                            }
                        };

                        let now = writer_clock.sample();
                        match msg {
                            ActorMsg::Shutdown { reply } => {
                                let open = open_work(engine.writer_mut())
                                    .inspect_err(|error| {
                                        tracing::warn!(%error, "cannot count the open leases");
                                    })
                                    .ok();
                                shutdown_reply = Some((reply, open));
                                break;
                            }
                            ActorMsg::Ledger { publish, job } => {
                                let reply = job(engine.writer_mut());
                                if publish {
                                    publisher.publish(
                                        &mut engine,
                                        now.wall_s,
                                        &cached_doctor,
                                        &telemetry,
                                    );
                                }
                                reply();
                            }
                            ActorMsg::ClockTick { reply } => {
                                let res = engine
                                    .reaper_clock_tick(&now, 5)
                                    .map(|(det, affected)| {
                                        if !affected.is_empty() {
                                            writer_outbox_notify.notify_one();
                                        }
                                        det
                                    })
                                    .map_err(|e| e.to_string());
                                if let Ok(
                                    detection @ (SleepDetection::RebootDetected
                                    | SleepDetection::SleepGapDetected { .. }),
                                ) = &res
                                {
                                    writer_wake.send_modify(|wake| {
                                        wake.generation += 1;
                                        wake.wall_s = now.wall_s;
                                        wake.detection = detection.clone();
                                    });
                                    telemetry.colab_verified = false;
                                    telemetry.account_colab_verified.clear();
                                }
                                if simulation {
                                    let _ = engine.auto_finalize_settled_leases(now.wall_s);
                                }
                                publisher.publish(
                                    &mut engine,
                                    now.wall_s,
                                    &cached_doctor,
                                    &telemetry,
                                );
                                let _ = reply.send(res);
                            }
                            ActorMsg::ColabCheck {
                                profile_id,
                                check,
                                reconcile,
                                reply,
                            } => {
                                let saved = engine
                                    .writer_mut()
                                    .record_profile_observation_and_reconcile(
                                        &profile_id,
                                        &check,
                                        reconcile.as_deref(),
                                    )
                                    .inspect_err(|error| {
                                        tracing::warn!(%error, "account check not saved");
                                    })
                                    .ok();
                                let ok = saved.is_some();
                                telemetry
                                    .account_colab_verified
                                    .insert(profile_id.clone(), ok);
                                telemetry
                                    .account_colab_storage_error
                                    .insert(profile_id.clone(), !ok);
                                if profile_id == DEFAULT_PROFILE_ID {
                                    telemetry.colab_verified = ok;
                                    telemetry.colab_storage_error = !ok;
                                }
                                if ok
                                    && reconcile
                                        .as_deref()
                                        .and_then(|r| r.verified_email_hash.as_deref())
                                        .is_some()
                                {
                                    if let Some((obs, agy_ok, ref agy_json, ref agy_hash)) =
                                        last_agy_sample
                                    {
                                        let _ = engine.upsert_agy_quota_with_identity(
                                            agy_hash.as_deref(),
                                            obs,
                                            agy_ok,
                                            agy_json.as_str(),
                                        );
                                    }
                                    if let Ok((active_pid, agy_map)) =
                                        engine.read_account_agy_cache()
                                    {
                                        telemetry.active_agy_profile_id = active_pid;
                                        telemetry.account_agy_cache = agy_map;
                                        telemetry.account_agy_synced = true;
                                    }
                                }
                                publisher.publish(
                                    &mut engine,
                                    now.wall_s,
                                    &cached_doctor,
                                    &telemetry,
                                );
                                let _ = reply.send(saved);
                            }
                            ActorMsg::ApplyTelemetry(first) => {
                                // Group-commit any already-queued telemetry updates unless priority stop awaits.
                                let mut batch = vec![first];
                                while priority_rx.is_empty() && batch.len() < 16 {
                                    match normal_rx.try_recv() {
                                        Ok(ActorMsg::ApplyTelemetry(next)) => batch.push(next),
                                        Ok(other) => {
                                            staged_msg = Some(other);
                                            break;
                                        }
                                        Err(_) => break,
                                    }
                                }
                                let mut global_sql_items: Vec<(
                                    &str,
                                    i64,
                                    bool,
                                    &str,
                                    Option<&str>,
                                )> = Vec::new();
                                for item in &batch {
                                    item.payload.apply_to_memory(&mut telemetry);
                                    if let Some(pid) = item.payload.account_profile_id() {
                                        let _ = engine.upsert_account_telemetry(
                                            pid,
                                            item.payload.source_key(),
                                            item.observed_wall_s,
                                            item.ok,
                                            item.payload_json.as_str(),
                                            item.audit_note.as_deref(),
                                        );
                                    } else {
                                        global_sql_items.push((
                                            item.payload.source_key(),
                                            item.observed_wall_s,
                                            item.ok,
                                            item.payload_json.as_str(),
                                            item.audit_note.as_deref(),
                                        ));
                                        if let TypedTelemetry::AgyQuota {
                                            ref account_email_hash,
                                            ..
                                        } = item.payload
                                        {
                                            last_agy_sample = Some((
                                                item.observed_wall_s,
                                                item.ok,
                                                item.payload_json.clone(),
                                                account_email_hash.clone(),
                                            ));
                                            let _ = engine.upsert_agy_quota_with_identity(
                                                account_email_hash.as_deref(),
                                                item.observed_wall_s,
                                                item.ok,
                                                item.payload_json.as_str(),
                                            );
                                            if let Ok((active_pid, agy_map)) =
                                                engine.read_account_agy_cache()
                                            {
                                                telemetry.active_agy_profile_id = active_pid;
                                                telemetry.account_agy_cache = agy_map;
                                                telemetry.account_agy_synced = true;
                                            }
                                        }
                                    }
                                }
                                let _ = engine.upsert_telemetry_batch(&global_sql_items);
                                publisher.publish(
                                    &mut engine,
                                    now.wall_s,
                                    &cached_doctor,
                                    &telemetry,
                                );
                                for item in batch {
                                    let _ = item.reply.send(());
                                }
                            }
                            ActorMsg::UpdateDoctor { report, reply } => {
                                cached_doctor = report;
                                publisher.publish(
                                    &mut engine,
                                    now.wall_s,
                                    &cached_doctor,
                                    &telemetry,
                                );
                                let _ = reply.send(());
                            }
                            ActorMsg::QueryOutbox { limit, reply } => {
                                if !simulation {
                                    let _ = reply.send(vec![]);
                                    continue;
                                }
                                let items = engine.pending_outbox_items(limit).unwrap_or_default();
                                let _ = reply.send(items);
                            }
                            ActorMsg::MarkOutbox {
                                outbox_id,
                                status,
                                reply,
                            } => {
                                if !simulation {
                                    let _ = reply.send(());
                                    continue;
                                }
                                let _ = engine.set_outbox_status(outbox_id, status, now.wall_s);
                                publisher.publish(
                                    &mut engine,
                                    now.wall_s,
                                    &cached_doctor,
                                    &telemetry,
                                );
                                let _ = reply.send(());
                            }
                            ActorMsg::QuerySettling { reply } => {
                                if !simulation {
                                    let _ = reply.send(vec![]);
                                    continue;
                                }
                                let items = engine.settling_leases().unwrap_or_default();
                                let _ = reply.send(items);
                            }
                            ActorMsg::FinalizeReadySettlements { reply } => {
                                if !simulation {
                                    let _ = reply.send(vec![]);
                                    continue;
                                }
                                let finalized = engine
                                    .auto_finalize_settled_leases(now.wall_s)
                                    .unwrap_or_default();
                                if !finalized.is_empty() {
                                    publisher.publish(
                                        &mut engine,
                                        now.wall_s,
                                        &cached_doctor,
                                        &telemetry,
                                    );
                                }
                                let _ = reply.send(finalized);
                            }
                            ActorMsg::Command { envelope, reply } => {
                                if !simulation
                                    && matches!(
                                        envelope.request,
                                        IpcRequest::RequestLease { .. }
                                            | IpcRequest::RequestStop { .. }
                                            | IpcRequest::StopTargets { .. }
                                            | IpcRequest::ConfirmRelease { .. }
                                            | IpcRequest::FinalizeSettlement { .. }
                                            | IpcRequest::ClearReconciliation { .. }
                                            | IpcRequest::TriggerReconcile
                                    )
                                {
                                    let _ = reply.send(error_resp(
                                        envelope.idempotency_key,
                                        "monitor_only",
                                        "Colab monitoring only. Check the runtime in Google Colab.",
                                    ));
                                    continue;
                                }
                                if writer_admissions_closed.load(Ordering::SeqCst)
                                    && matches!(envelope.request, IpcRequest::RequestLease { .. })
                                {
                                    let _ = reply.send(error_resp(
                                        envelope.idempotency_key,
                                        "shutting_down",
                                        SHUTTING_DOWN,
                                    ));
                                    continue;
                                }
                                let effects = handle_envelope(
                                    &mut engine,
                                    simulation,
                                    envelope,
                                    now.wall_s,
                                    &cached_doctor,
                                    &mut telemetry,
                                );
                                if effects.wake_outbox {
                                    writer_outbox_notify.notify_one();
                                }
                                if effects.wake_settlement {
                                    writer_settlement_notify.notify_one();
                                }
                                if effects.mutated {
                                    publisher.publish(
                                        &mut engine,
                                        now.wall_s,
                                        &cached_doctor,
                                        &telemetry,
                                    );
                                }
                                let _ = reply.send(effects.response);
                            }
                        }
                    }
                    // Close the ledger before the caller of `shutdown` continues.
                    drop(engine);
                    drop(publisher);
                    if let Some((reply, open)) = shutdown_reply {
                        let _ = reply.send(open);
                    }
                });
            })
            .map_err(|e| EngineError::Store(StoreError::Io(e)))?;

        let attach_proxies = AttachProxyRegistry::default();
        Ok(Self {
            priority_tx,
            normal_tx,
            latest_bundle,
            snapshot_rx,
            seq_tx,
            sync_notify,
            sync_gen_tx,
            outbox_notify,
            settlement_notify,
            schema_version,
            ledger_kind,
            cooldown_s,
            policy,
            clock,
            provider,
            daemon_instance_id,
            stop_notify: Arc::new(Notify::new()),
            orchestrator_notify: Arc::new(Notify::new()),
            gce_notify: Arc::new(Notify::new()),
            gce_stop_notify: Arc::new(Notify::new()),
            gce_workers_ready: Arc::new(AtomicBool::new(false)),
            proxy_revoker: attach_proxies.downgrade(),
            attach_proxies,
            observation_locks: Arc::default(),
            closing: watch::Sender::new(false),
            wake,
            admissions_closed,
            new_stops: Arc::default(),
        })
    }

    /// The time source of this daemon. It is the host clock unless a test replaced it.
    pub fn now(&self) -> ClockSample {
        self.clock.sample()
    }

    pub fn provider(&self) -> Option<Arc<ProviderRuntime>> {
        self.provider.clone()
    }

    pub fn ledger_kind(&self) -> LedgerKind {
        self.ledger_kind
    }

    pub fn daemon_instance_id(&self) -> u64 {
        self.daemon_instance_id
    }

    pub fn stop_notifier(&self) -> Arc<Notify> {
        self.stop_notify.clone()
    }

    pub fn orchestrator_notifier(&self) -> Arc<Notify> {
        self.orchestrator_notify.clone()
    }

    pub fn gce_notifier(&self) -> Arc<Notify> {
        self.gce_notify.clone()
    }

    pub fn gce_stop_notifier(&self) -> Arc<Notify> {
        self.gce_stop_notify.clone()
    }

    pub fn mark_gce_workers_ready(&self) {
        self.gce_workers_ready.store(true, Ordering::SeqCst);
    }

    pub fn clear_gce_workers_ready(&self) {
        self.gce_workers_ready.store(false, Ordering::SeqCst);
    }

    pub fn gce_workers_ready(&self) -> bool {
        self.gce_workers_ready.load(Ordering::SeqCst)
    }

    pub fn wake_state(&self) -> WakeState {
        self.wake.borrow().clone()
    }

    /// Refuse each new lease and each new proxy from now on. Stops stay open.
    ///
    /// The writer thread reads this flag inside the admission job. A job that runs before a later
    /// ledger read is in that read, and a job that runs after it sees the flag.
    pub fn close_admissions(&self) {
        self.admissions_closed.store(true, Ordering::SeqCst);
        self.closing.send_replace(true);
    }

    /// Wait until shutdown begins.
    async fn closing(&self) {
        // The sender lives as long as this handle, so the wait cannot fail.
        let _ = self.closing.subscribe().wait_for(|closing| *closing).await;
    }

    /// The turn of one account profile. Hold it from the provider read to the stored result, so
    /// that an older answer never follows a newer one into the ledger.
    pub(crate) async fn observation_turn(
        &self,
        profile_id: &str,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self
            .observation_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(profile_id.to_string())
            .or_default()
            .clone();
        lock.lock_owned().await
    }

    /// The count of confirmed removals, for a sighting that a request is about to ask for. Read
    /// it before the request: without it, the answer cannot be ordered against a removal.
    pub(crate) async fn current_removal_seq(&self) -> Result<i64, String> {
        self.ledger_urgent_read(|writer| writer.current_removal_seq())
            .await
            .inspect_err(|error| tracing::warn!(%error, "cannot read the removal count"))
            .map_err(|error| format!("Cannot read the removal count: {error}"))
    }

    fn admissions_closed(&self) -> bool {
        self.admissions_closed.load(Ordering::SeqCst)
    }

    /// Close every local proxy session.
    pub fn revoke_proxies(&self) {
        self.attach_proxies.revoke_all();
    }

    /// Close every proxy session of one lease. This also works from a proxy session.
    pub fn revoke_lease_proxies(&self, lease_id: &str) {
        self.proxy_revoker.revoke_lease(lease_id);
    }

    /// The runtime of this lease shows another image than the verified one. Record that, so that
    /// nothing attaches before a new G4 passes, and close every proxy session of the lease. It
    /// runs to its end also if the caller goes away.
    pub(crate) async fn invalidate_lease_image(&self, lease_id: String) {
        let daemon = self.clone();
        let task = tokio::spawn(async move {
            let (id, now) = (lease_id.clone(), daemon.now().wall_s);
            if let Err(error) = daemon
                .ledger_urgent(move |writer| writer.mark_lease_image_changed(&id, now))
                .await
            {
                tracing::warn!(%error, "image change not saved");
            }
            daemon.revoke_lease_proxies(&lease_id);
            daemon.orchestrator_notify.notify_one();
        });
        let _ = task.await;
    }

    /// The open work as the ledger holds it now.
    pub async fn open_lease_count(&self) -> Result<usize, StoreError> {
        self.ledger_read(|writer| open_work(writer)).await
    }

    /// Record the nonce of an accepted approval proof. False if the ledger already holds it.
    pub(crate) async fn consume_human_nonce(
        &self,
        nonce: String,
        ttl_s: u64,
    ) -> Result<bool, StoreError> {
        let wall_s = self.now().wall_s;
        self.ledger_job(false, false, move |writer| {
            writer.consume_human_nonce(&nonce, wall_s, ttl_s)
        })
        .await
    }

    /// Tell the stop worker to try these leases now, whatever their backoff says.
    fn note_new_stop(&self, lease_ids: &[String]) {
        self.new_stops
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(lease_ids.iter().cloned());
        self.stop_notify.notify_one();
    }

    pub(crate) fn take_new_stops(&self) -> HashSet<String> {
        std::mem::take(
            &mut self
                .new_stops
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// A handle for a proxy session. It does not keep the proxies alive, so they stop when the
    /// last handle of a caller goes.
    pub(crate) fn detached_from_proxies(&self) -> Self {
        Self {
            attach_proxies: AttachProxyRegistry::default(),
            ..self.clone()
        }
    }

    /// Stop the writer thread and wait until it closed the ledger. Queued work ahead of this call
    /// still runs; later calls fail.
    pub async fn shutdown(&self) {
        let _ = self.shutdown_and_count_open().await;
    }

    /// [`Self::shutdown`], with the count of the open work from the last step of the writer
    /// thread. `None` if the ledger could not be read.
    pub async fn shutdown_and_count_open(&self) -> Option<usize> {
        self.attach_proxies.revoke_all();
        let (reply, rx) = oneshot::channel();
        self.normal_tx
            .send(ActorMsg::Shutdown { reply })
            .await
            .ok()?;
        rx.await.ok().flatten()
    }

    async fn ledger_job<T: Send + 'static>(
        &self,
        urgent: bool,
        publish: bool,
        work: impl FnOnce(&mut LedgerWriter) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let (tx, rx) = oneshot::channel();
        let job: LedgerJob = Box::new(move |writer| {
            let result = work(writer);
            Box::new(move || {
                let _ = tx.send(result);
            })
        });
        let message = ActorMsg::Ledger { publish, job };
        let sent = if urgent {
            self.priority_tx.send(message).is_ok()
        } else {
            self.normal_tx.send(message).await.is_ok()
        };
        if !sent {
            return Err(stopped());
        }
        rx.await.unwrap_or_else(|_| Err(stopped()))
    }

    /// Run a ledger change and publish a new snapshot.
    pub(crate) async fn ledger<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut LedgerWriter) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        self.ledger_job(false, true, work).await
    }

    /// Read from the ledger on the writer thread.
    pub(crate) async fn ledger_read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut LedgerWriter) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        self.ledger_job(false, false, work).await
    }

    /// [`Self::ledger`] ahead of all queued telemetry. For stops.
    pub(crate) async fn ledger_urgent<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut LedgerWriter) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        self.ledger_job(true, true, work).await
    }

    pub(crate) async fn ledger_urgent_read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut LedgerWriter) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        self.ledger_job(true, false, work).await
    }

    pub(crate) async fn account(&self, profile_id: &str) -> Option<AccountProfileView> {
        let id = profile_id.to_string();
        self.ledger_urgent_read(move |writer| {
            Ok(writer
                .list_accounts()?
                .into_iter()
                .find(|a| a.profile_id == id))
        })
        .await
        .ok()
        .flatten()
    }

    /// Trigger a policy stop on Mac system sleep (`STOP_ON_SLEEP` leases).
    pub async fn request_power_sleep_stop(
        &self,
        lease_ids: Vec<String>,
    ) -> Result<StopRecord, StoreError> {
        self.stop_leases(
            format!("power-sleep:{}", uuid::Uuid::new_v4()),
            lease_ids,
            "Mac system sleep policy".into(),
        )
        .await
    }

    /// Count non-terminal GCE leases plus pending/dispatched/failed GCE delete intents.
    pub async fn open_gce_work_count(&self) -> Result<usize, StoreError> {
        self.ledger_read(|w| w.open_gce_work_count()).await
    }

    /// Read all GCE builder leases from the ledger on the urgent lane.
    pub async fn gce_leases(&self) -> Result<Vec<ultra_store::GceLeaseRecord>, StoreError> {
        self.ledger_urgent_read(|w| w.gce_leases()).await
    }

    /// Trigger a policy stop on GCE builder leases on Mac system sleep (`STOP_ON_SLEEP`).
    pub async fn request_gce_power_sleep_stop(
        &self,
        lease_ids: Vec<String>,
    ) -> Result<(Vec<String>, Vec<i64>), StoreError> {
        let now = self.now().wall_s;
        let out = self
            .ledger_urgent(move |w| {
                w.record_gce_stop_targets(&lease_ids, "Mac system sleep policy", now)
            })
            .await?;
        self.gce_notify.notify_one();
        self.gce_stop_notify.notify_one();
        Ok(out)
    }

    /// Record a stop of exactly these leases and wake the stop worker.
    pub(crate) async fn stop_leases(
        &self,
        key: String,
        lease_ids: Vec<String>,
        reason: String,
    ) -> Result<StopRecord, StoreError> {
        let now = self.now().wall_s;
        let record = self
            .ledger_urgent(move |writer| {
                writer.record_stop_selected(&key, &lease_ids, &reason, now)
            })
            .await?;
        self.after_stop(&record);
        Ok(record)
    }

    /// Close the doors of the stopped leases and wake the workers.
    fn after_stop(&self, record: &StopRecord) {
        for lease_id in &record.affected {
            self.revoke_lease_proxies(lease_id);
        }
        self.note_new_stop(&record.affected);
        self.gce_stop_notify.notify_one();
        self.settlement_notify.notify_one();
    }

    /// [`Self::stop_leases`] for a stop whose gate failure the ledger refused: new admissions
    /// then wait until a person reconciles. `lost` says which failure is missing.
    pub(crate) async fn stop_leases_needing_reconciliation(
        &self,
        key: String,
        lease_ids: Vec<String>,
        reason: String,
        lost: String,
    ) -> Result<StopRecord, StoreError> {
        let now = self.now().wall_s;
        let record = self
            .ledger_urgent(move |writer| {
                writer.record_stop_needing_reconciliation(&key, &lease_ids, &reason, now, &lost)
            })
            .await?;
        self.after_stop(&record);
        Ok(record)
    }

    /// [`Self::stop_leases`] for a gate failure: the stop and the failure commit together.
    pub(crate) async fn stop_leases_with_gate_failure(
        &self,
        key: String,
        lease_ids: Vec<String>,
        reason: String,
        failure: LeaseGateRow,
    ) -> Result<StopRecord, StoreError> {
        let now = self.now().wall_s;
        let record = self
            .ledger_urgent(move |writer| {
                writer.record_stop_with_gate_failure(
                    &key,
                    &lease_ids,
                    &reason,
                    now,
                    &failure.record(),
                )
            })
            .await?;
        self.after_stop(&record);
        Ok(record)
    }

    /// Handle one IPC v4 request.
    ///
    /// The socket server must first check the caller and, for a human-gated request, the Touch ID
    /// proof. This method checks only that such a request carries a proof that names exactly this
    /// request.
    pub async fn dispatch_v4(&self, envelope: PublicIpcEnvelope) -> PublicIpcResponse {
        let key = envelope.idempotency_key.clone();
        let result = if envelope.protocol_version != PROTOCOL_VERSION_V4 {
            Err(V4Error::new(
                "protocol_mismatch",
                format!(
                    "expected protocol v{PROTOCOL_VERSION_V4}, received v{}",
                    envelope.protocol_version
                ),
            ))
        } else if envelope.request.tier() == IpcTier::HumanGated
            && !envelope.human_auth.as_ref().is_some_and(|proof| {
                envelope
                    .request
                    .canonical_request_hash()
                    .is_ok_and(|hash| hash == proof.canonical_request_sha256)
            })
        {
            Err(V4Error::new(
                "human_auth_required",
                "This request needs a proof of approval for exactly these values.",
            ))
        } else {
            self.route_v4(envelope).await
        };
        let (ok, payload) = match result {
            Ok(payload) => (
                !matches!(
                    payload,
                    PublicIpcPayload::RuntimeRejected { .. }
                        | PublicIpcPayload::GceBuildRejected { .. }
                ),
                payload,
            ),
            Err(error) => (
                false,
                PublicIpcPayload::Error {
                    code: error.code.into(),
                    message: error.message,
                },
            ),
        };
        PublicIpcResponse {
            protocol_version: PROTOCOL_VERSION_V4,
            ok,
            idempotency_key: key,
            payload,
        }
    }

    async fn route_v4(&self, envelope: PublicIpcEnvelope) -> Result<PublicIpcPayload, V4Error> {
        use PublicIpcRequest as R;
        let PublicIpcEnvelope {
            idempotency_key: key,
            caller,
            human_auth,
            request,
            ..
        } = envelope;
        let ack = |message: String| Ok(PublicIpcPayload::Ack { message });
        let snapshot = || Ok(PublicIpcPayload::Snapshot(self.latest_snapshot_arc()));
        match request {
            R::StopSelected { lease_ids, reason } => {
                self.stop_v4(key, lease_ids, reason, false).await
            }
            R::StopAllConfirmed {
                expected_lease_ids,
                reason,
            } => self.stop_v4(key, expected_lease_ids, reason, true).await,
            R::Disconnect {
                lease_id,
                connection_id,
            } => {
                // Revoke first: a ledger failure must not leave the proxy open.
                self.attach_proxies
                    .revoke(&lease_id, connection_id.as_deref());
                let now = self.now().wall_s;
                let closed = self
                    .ledger_urgent(move |writer| {
                        writer.disconnect_connection(&lease_id, connection_id.as_deref(), now)
                    })
                    .await?;
                ack(format!(
                    "Closed {closed} connection(s). The runtime keeps running."
                ))
            }
            R::ApproveRuntime(wanted) => {
                let approval = self.new_approval(
                    human_auth,
                    NewApprovalFields {
                        kind: ApprovalKind::Runtime,
                        profile_id: wanted.profile_id,
                        owner_id: wanted.owner_id,
                        hardware_key: wanted.hardware_key,
                        workload: wanted.workload,
                        sleep_policy: wanted.sleep_policy,
                        diagnostic_sha256: None,
                        max_ttl_s: wanted.max_ttl_s,
                        max_reservation_mcu: wanted.max_reservation_mcu,
                        expires_wall_s: wanted.expires_wall_s,
                    },
                )?;
                self.issue_approval_v4(approval).await
            }
            R::ApproveCalibration(wanted) => {
                if CalibrationProgram::from_sha256(&wanted.diagnostic_sha256).is_none() {
                    return Err(V4Error::new(
                        "rejected",
                        "The diagnostic hash does not match a program of this build.",
                    ));
                }
                if wanted.max_ttl_s.0 == 0
                    || wanted.max_ttl_s.0 > CALIBRATION_MAX_TTL_S
                    || wanted.max_reservation_mcu.0 > CALIBRATION_MAX_RESERVATION_MCU
                {
                    return Err(V4Error::new(
                        "rejected",
                        "A calibration runs at most 1200 s and reserves at most 33 CU.",
                    ));
                }
                let approval = self.new_approval(
                    human_auth,
                    NewApprovalFields {
                        kind: ApprovalKind::Calibration,
                        profile_id: wanted.profile_id,
                        owner_id: wanted.owner_id,
                        hardware_key: wanted.hardware_key,
                        workload: WorkloadProfile::Calibration,
                        sleep_policy: SleepPolicy::StopOnSleep,
                        diagnostic_sha256: Some(wanted.diagnostic_sha256),
                        max_ttl_s: wanted.max_ttl_s,
                        max_reservation_mcu: wanted.max_reservation_mcu,
                        expires_wall_s: wanted.expires_wall_s,
                    },
                )?;
                self.issue_approval_v4(approval).await
            }
            R::StartCalibration {
                approval_id,
                profile_id,
                ttl_s,
                diagnostic_sha256,
            } => {
                let Some(program) = CalibrationProgram::from_sha256(&diagnostic_sha256) else {
                    return Err(V4Error::new(
                        "rejected",
                        "The diagnostic hash does not match a program of this build.",
                    ));
                };
                let id = approval_id.clone();
                let approval = self
                    .ledger_read(move |writer| writer.approval_record(&id))
                    .await?
                    .filter(|a| a.kind == ApprovalKind::Calibration && a.profile_id == profile_id)
                    .ok_or_else(|| {
                        V4Error::new(
                            "rejected",
                            "No calibration approval with this ID and account.",
                        )
                    })?;
                let request = RuntimeLeaseRequest {
                    profile_id,
                    owner_id: approval.owner_id,
                    hardware_key: approval.hardware_key,
                    workload: WorkloadProfile::Calibration,
                    sleep_policy: approval.sleep_policy,
                    ttl_s,
                    tail_s: None,
                    job_label: program.job_label().into(),
                    approval_id: Some(approval_id),
                    replacing_lease_id: None,
                };
                self.admit_v4(key, request, Some(diagnostic_sha256)).await
            }
            R::ClearReconciliation { note } => {
                let now = self.now().wall_s;
                self.ledger(move |writer| writer.clear_reconciliation_flag(now, &note))
                    .await?;
                ack("Reconciliation cleared.".into())
            }
            R::ConfirmAmbiguousAbsent { lease_id, note } => {
                let now = self.now().wall_s;
                self.ledger(move |writer| writer.confirm_ambiguous_absent(&lease_id, &note, now))
                    .await?;
                self.settlement_notify.notify_one();
                ack("Absence confirmed. The settlement cooldown started.".into())
            }
            R::ClearUnresolvedHold {
                settlement_id,
                note,
            } => {
                let now = self.now().wall_s;
                self.ledger(move |writer| writer.clear_unresolved_hold(&settlement_id, &note, now))
                    .await?;
                ack("Unresolved hold closed.".into())
            }
            R::UpsertAccount(a) => {
                let request = IpcRequest::UpsertAccount {
                    profile_id: a.profile_id,
                    alias: a.alias,
                    short_code: a.short_code,
                    colab_auth: a.colab_auth,
                    keychain_service: a.keychain_service,
                    keychain_account: a.keychain_account,
                    gcp_project_id: a.gcp_project_id,
                    bq_billing_table: a.bq_billing_table,
                    gcloud_config: a.gcloud_config,
                    adc_credentials_path: a.adc_credentials_path,
                    enabled: a.enabled,
                };
                self.forward_v3(key, caller, request).await
            }
            R::RequestRuntime(request) => {
                if request.workload == WorkloadProfile::Calibration {
                    return Err(V4Error::new("rejected", "Use StartCalibration."));
                }
                self.admit_v4(key, request, None).await
            }
            R::ConnectRuntime { lease_id } => {
                if self.admissions_closed() {
                    return Err(V4Error::new("shutting_down", SHUTTING_DOWN));
                }
                let view = self.attach_proxies.connect(self, &lease_id).await?;
                Ok(PublicIpcPayload::ConnectionReady(view))
            }
            R::SetActiveAgyAccount { profile_id } => {
                let request = IpcRequest::SetActiveAgyAccount { profile_id };
                self.forward_v3(key, caller, request).await
            }
            R::RecordGcpSpend {
                account_id,
                owner_id,
                project_id,
                route,
                cost_uusd,
            } => {
                let request = IpcRequest::RecordGcpSpend {
                    account_id,
                    owner_id,
                    project_id,
                    route,
                    cost_uusd,
                };
                self.forward_v3(key, caller, request).await
            }
            R::RecordFlowUsage {
                owner_id,
                video_delta,
                music_delta,
                note,
            } => {
                let request = IpcRequest::RecordFlowUsage {
                    owner_id,
                    video_delta,
                    music_delta,
                    note,
                };
                self.forward_v3(key, caller, request).await
            }
            R::TriggerReconcile => {
                let detection = self
                    .trigger_clock_tick()
                    .await
                    .map_err(|e| V4Error::new("reconcile_error", e))?;
                self.orchestrator_notify.notify_one();
                self.stop_notify.notify_one();
                self.settlement_notify.notify_one();
                ack(format!("Clock reconcile tick: {detection:?}"))
            }
            R::SyncTelemetry => {
                self.forward_v3(key, caller, IpcRequest::SyncTelemetry)
                    .await
            }
            R::SyncTelemetryWait => {
                self.forward_v3(key, caller, IpcRequest::SyncTelemetryWait)
                    .await
            }
            R::RefreshColab => {
                let Some(provider) = &self.provider else {
                    return self.forward_v3(key, caller, IpcRequest::RefreshColab).await;
                };
                let accounts = self.ledger_read(|writer| writer.list_accounts()).await?;
                for account in accounts.into_iter().filter(|a| a.enabled) {
                    // The person can have signed in again: read the Keychain, not the cache.
                    provider.invalidate_session(&account.profile_id).await;
                    if let Err(error) = observe_profile(self, &account.profile_id).await {
                        tracing::warn!(profile_id = %account.profile_id, %error, "refresh failed");
                    }
                }
                snapshot()
            }
            R::RefreshColabAccount { profile_id } => {
                if self.provider.is_none() {
                    let request = IpcRequest::RefreshColabAccount { profile_id };
                    return self.forward_v3(key, caller, request).await;
                }
                // The person can have signed in again: read the Keychain, not the cache.
                if let Some(provider) = &self.provider {
                    provider.invalidate_session(&profile_id).await;
                }
                observe_profile(self, &profile_id)
                    .await
                    .map_err(|e| V4Error::new("refresh_failed", e))?;
                snapshot()
            }
            R::Ping => Ok(PublicIpcPayload::Pong {
                daemon_pid: std::process::id(),
                daemon_instance_id: self.daemon_instance_id,
                ledger_version: self.schema_version,
                protocol_version: PROTOCOL_VERSION_V4,
            }),
            // One answer only: the socket server turns a subscription into a stream.
            R::GetSnapshot | R::Subscribe { .. } => snapshot(),
            R::RunDoctor => self.forward_v3(key, caller, IpcRequest::RunDoctor).await,
            R::RunLocalProbes => {
                self.forward_v3(key, caller, IpcRequest::RunLocalProbes)
                    .await
            }
            R::RunGateVerifiers { profile_id, gates } => {
                crate::gate_verifiers::run_verifiers(self, &profile_id, &gates)
                    .await
                    .map_err(|e| V4Error::new("verify_gates_failed", e))?;
                snapshot()
            }
            R::Search { query, limit } => {
                self.forward_v3(key, caller, IpcRequest::Search { query, limit })
                    .await
            }
            R::ApproveGceBuild(wanted) => {
                if self.admissions_closed() {
                    return Err(V4Error::new("shutting_down", SHUTTING_DOWN));
                }
                let proof = human_auth.ok_or_else(|| {
                    V4Error::new("human_auth_required", "Touch ID or password approval is required.")
                })?;
                let profile_id = wanted.spec.profile_id.clone();
                let verified_subject = self
                    .ledger_read(move |w| {
                        Ok(w.list_accounts()?
                            .into_iter()
                            .find(|a| a.profile_id == profile_id)
                            .and_then(|a| a.verified_subject_id))
                    })
                    .await?
                    .filter(|s| s.len() == 64)
                    .ok_or_else(|| {
                        V4Error::new("subject_unverified", "Verify the Google account before approving a GCE build.")
                    })?;
                let now = self.now().wall_s;
                let approval_id = format!("gce-app-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
                let summary = ultra_contract::GceApprovalSummaryView {
                    approval_id: approval_id.clone(),
                    profile_id: wanted.spec.profile_id.clone(),
                    owner_id: wanted.spec.owner_id.clone(),
                    project_id: wanted.spec.project_id.clone(),
                    zone: wanted.spec.zone.clone(),
                    machine_type: wanted.spec.machine_type.clone(),
                    bundle_sha256: wanted.spec.bundle_sha256.clone(),
                    bootstrap_sha256: wanted.spec.bootstrap_sha256.clone(),
                    max_ttl_s: wanted.max_ttl_s,
                    max_reservation_uusd: wanted.max_reservation_uusd,
                    expires_wall_s: wanted.expires_wall_s,
                    consumed_by_lease_id: None,
                };
                let new_approval = ultra_store::NewGceApproval {
                    approval_id,
                    profile_id: wanted.spec.profile_id.clone(),
                    verified_subject_id: verified_subject,
                    owner_id: wanted.spec.owner_id.clone(),
                    spec: wanted.spec,
                    max_ttl_s: wanted.max_ttl_s,
                    max_reservation_uusd: wanted.max_reservation_uusd,
                    created_wall_s: now,
                    expires_wall_s: wanted.expires_wall_s,
                    human_auth_nonce: proof.policy_nonce,
                    canonical_request_sha256: proof.canonical_request_sha256,
                };
                self.ledger(move |w| w.issue_gce_approval(&new_approval))
                    .await?;
                Ok(PublicIpcPayload::GceApprovalIssued(summary))
            }
            R::RequestGceBuild(req) => {
                let policy = self.policy;
                let now = self.now();
                let store_req = ultra_store::GceAdmissionRequest {
                    idempotency_key: key,
                    approval_id: req.approval_id,
                    build_id: req.build_id,
                    spec: req.spec,
                    ttl_s: req.ttl_s,
                    tail_s: req.tail_s,
                    wall_s: now.wall_s,
                    monotonic_ns: now.monotonic_ns,
                };
                let closed = self.admissions_closed.clone();
                let gce_ready = self.gce_workers_ready.clone();
                let outcome = self
                    .ledger(move |w| {
                        if closed.load(Ordering::SeqCst) {
                            return Err(StoreError::Domain(SHUTTING_DOWN.into()));
                        }
                        if !gce_ready.load(Ordering::SeqCst) {
                            return Err(StoreError::Domain(
                                "GCE workers are unavailable; admission refused".into(),
                            ));
                        }
                        w.admit_gce_lease(&policy, &store_req)
                    })
                    .await?;
                Ok(match outcome.lease_id {
                    Some(lease_id) => {
                        self.gce_notify.notify_one();
                        PublicIpcPayload::GceBuildAdmitted {
                            lease_id,
                            decision: outcome.decision,
                        }
                    }
                    None => PublicIpcPayload::GceBuildRejected {
                        decision: outcome.decision,
                    },
                })
            }
            R::StopGceBuilds { lease_ids, reason } => {
                if lease_ids.is_empty() || !lease_ids.iter().all(|id| id.starts_with("gce-")) {
                    return Err(V4Error::new(
                        "rejected",
                        "StopGceBuilds only accepts non-empty GCE lease IDs.",
                    ));
                }
                self.stop_v4(key, lease_ids, reason, false).await
            }
            R::GetGceStatus => {
                let now = self.now().wall_s;
                let status = self.ledger_read(move |w| w.gce_status_view(now)).await?;
                Ok(PublicIpcPayload::GceStatus(status))
            }
        }
    }

    async fn stop_v4(
        &self,
        key: String,
        lease_ids: Vec<String>,
        reason: String,
        all: bool,
    ) -> Result<PublicIpcPayload, V4Error> {
        let now = self.now().wall_s;
        // A client key must never match the key of an automatic stop: the reaper would then get
        // a conflict instead of a stop.
        let key = format!("ipc:{key}");
        let record = self
            .ledger_urgent(move |writer| {
                if all {
                    writer.record_stop_all_confirmed(&key, &lease_ids, &reason, now)
                } else {
                    writer.record_stop_selected(&key, &lease_ids, &reason, now)
                }
            })
            .await?;
        self.after_stop(&record);
        Ok(PublicIpcPayload::StopAccepted {
            outcome: if !record.outbox_ids.is_empty() {
                KillOutcome::StopRequested
            } else if !record.voided.is_empty() {
                // None of them ever had a runtime.
                KillOutcome::Settled
            } else {
                // The provider already confirmed the release.
                KillOutcome::SettlementPending
            },
            affected_lease_ids: record.affected,
            outbox_ids: record.outbox_ids,
        })
    }

    fn new_approval(
        &self,
        human_auth: Option<ultra_contract::HumanAuthProof>,
        fields: NewApprovalFields,
    ) -> Result<NewApproval, V4Error> {
        let proof = human_auth
            .ok_or_else(|| V4Error::new("human_auth_required", "The approval has no proof."))?;
        let now = self.now().wall_s;
        if fields.expires_wall_s <= now {
            return Err(V4Error::new("rejected", "The approval is already expired."));
        }
        Ok(NewApproval {
            approval_id: format!("appr-{}", uuid::Uuid::new_v4().simple()),
            kind: fields.kind,
            profile_id: fields.profile_id,
            // The ledger fills it from the account, inside the job that stores the approval.
            verified_subject_id: String::new(),
            owner_id: fields.owner_id,
            hardware_key: fields.hardware_key,
            workload: fields.workload,
            sleep_policy: fields.sleep_policy,
            diagnostic_sha256: fields.diagnostic_sha256,
            max_ttl_s: fields.max_ttl_s,
            max_reservation_mcu: fields.max_reservation_mcu,
            created_wall_s: now,
            expires_wall_s: fields.expires_wall_s,
            human_auth_nonce: proof.policy_nonce,
            canonical_request_sha256: proof.canonical_request_sha256,
        })
    }

    async fn issue_approval_v4(
        &self,
        mut approval: NewApproval,
    ) -> Result<PublicIpcPayload, V4Error> {
        let view = self
            .ledger(move |writer| {
                approval.verified_subject_id = writer
                    .list_accounts()?
                    .into_iter()
                    .find(|a| a.profile_id == approval.profile_id)
                    .and_then(|a| a.verified_subject_id)
                    .ok_or_else(|| {
                        StoreError::Domain("the account has no verified Google identity yet".into())
                    })?;
                writer.issue_approval(&approval)?;
                Ok(ApprovalSummaryView {
                    approval_id: approval.approval_id,
                    kind: approval.kind,
                    profile_id: approval.profile_id,
                    owner_id: approval.owner_id,
                    hardware_key: approval.hardware_key,
                    max_ttl_s: approval.max_ttl_s,
                    max_reservation_mcu: approval.max_reservation_mcu,
                    expires_wall_s: approval.expires_wall_s,
                    consumed_by_lease_id: None,
                    diagnostic_sha256: approval.diagnostic_sha256,
                })
            })
            .await?;
        Ok(PublicIpcPayload::ApprovalIssued(view))
    }

    async fn admit_v4(
        &self,
        key: String,
        wanted: RuntimeLeaseRequest,
        diagnostic_sha256: Option<String>,
    ) -> Result<PublicIpcPayload, V4Error> {
        if self.provider.is_none() {
            return Err(V4Error::new("runtime_disabled", "Provider access is off."));
        }
        if self.admissions_closed() {
            return Err(V4Error::new("shutting_down", SHUTTING_DOWN));
        }
        let policy = self.policy;
        let now = self.now();
        let request = RuntimeAdmissionRequest {
            idempotency_key: key,
            lease_id: format!("lease-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
            profile_id: wanted.profile_id,
            owner_id: wanted.owner_id,
            hardware_key: wanted.hardware_key,
            workload: wanted.workload,
            sleep_policy: wanted.sleep_policy,
            ttl_s: wanted.ttl_s,
            tail_s: wanted.tail_s,
            job_label: wanted.job_label,
            approval_id: wanted.approval_id,
            diagnostic_sha256,
            replacing_lease_id: wanted.replacing_lease_id,
            now_wall_s: now.wall_s,
            now_monotonic_ns: now.monotonic_ns,
        };
        // A repeat of an admitted request gets its first answer, with no new account read.
        let repeat = request.clone();
        let replay = self
            .ledger_read(move |writer| writer.replayed_admission(&repeat))
            .await?;
        let outcome = match replay {
            Some(outcome) => outcome,
            None => self.admit_after_new_read(policy, request).await?,
        };
        Ok(match outcome.lease_id {
            Some(lease_id) => {
                self.orchestrator_notify.notify_one();
                PublicIpcPayload::RuntimeAdmitted {
                    lease_id,
                    decision: outcome.decision,
                }
            }
            None => PublicIpcPayload::RuntimeRejected {
                decision: outcome.decision,
            },
        })
    }

    /// Admit on an account read that is made now. A calibration needs one that is at most 60 s
    /// old.
    async fn admit_after_new_read(
        &self,
        policy: AdmissionPolicy,
        mut request: RuntimeAdmissionRequest,
    ) -> Result<RuntimeAdmissionOutcome, V4Error> {
        match record_account_read(self, &request.profile_id).await {
            Ok(None) => {}
            // The stored failed check is now the newest, so admission refuses with its reasons.
            Ok(Some(issue)) => {
                tracing::warn!(
                    profile_id = %request.profile_id, ?issue,
                    "read before admission failed"
                );
            }
            // Nothing new is stored, so admission would judge an older check.
            Err(error) => {
                return Err(V4Error::new(
                    "observation_not_saved",
                    format!("The account check was not saved, so nothing was admitted. {error}"),
                ));
            }
        }
        let now = self.now();
        request.now_wall_s = now.wall_s;
        request.now_monotonic_ns = now.monotonic_ns;
        // The check on the writer thread is the one that counts: see `close_admissions`.
        let closed = self.admissions_closed.clone();
        Ok(self
            .ledger(move |writer| {
                if closed.load(Ordering::SeqCst) {
                    return Err(StoreError::Domain(SHUTTING_DOWN.into()));
                }
                writer.admit_runtime_lease(&policy, &request)
            })
            .await?)
    }

    async fn forward_v3(
        &self,
        idempotency_key: String,
        caller: String,
        request: IpcRequest,
    ) -> Result<PublicIpcPayload, V4Error> {
        let response = self
            .dispatch(IpcEnvelope {
                protocol_version: PROTOCOL_VERSION,
                idempotency_key,
                caller,
                request,
            })
            .await;
        match response.payload {
            IpcPayload::Snapshot(snap) => Ok(PublicIpcPayload::Snapshot(snap)),
            IpcPayload::SearchResults(hits) => Ok(PublicIpcPayload::SearchResults(hits)),
            IpcPayload::Ack { message } => Ok(PublicIpcPayload::Ack { message }),
            IpcPayload::Error { code, message } => {
                Err(V4Error::new("request_failed", format!("{code}: {message}")))
            }
            _ => Err(V4Error::new("request_failed", "Unexpected reply.")),
        }
    }

    pub fn cooldown_s(&self) -> u64 {
        self.cooldown_s
    }

    pub fn sync_notifier(&self) -> Arc<Notify> {
        self.sync_notify.clone()
    }

    pub fn outbox_notifier(&self) -> Arc<Notify> {
        self.outbox_notify.clone()
    }

    pub fn settlement_notifier(&self) -> Arc<Notify> {
        self.settlement_notify.clone()
    }

    pub fn subscribe_sync_generation(&self) -> watch::Receiver<u64> {
        self.sync_gen_tx.subscribe()
    }

    pub fn mark_sync_completed(&self) {
        self.sync_gen_tx.send_modify(|g| *g = g.wrapping_add(1));
    }

    pub fn trigger_sync(&self) {
        self.sync_notify.notify_one();
    }

    pub fn subscribe_snapshots(&self) -> watch::Receiver<CockpitSnapshot> {
        self.snapshot_rx.clone()
    }

    pub fn subscribe_seq(&self) -> watch::Receiver<u64> {
        self.seq_tx.subscribe()
    }

    /// Lock-free ~25 ns snapshot bundle load (pre-serialized HTTP JSON + ETag + Arc<CockpitSnapshot>).
    pub fn latest_snapshot_bundle(&self) -> Arc<SnapshotBundle> {
        self.latest_bundle.load_full()
    }

    /// Lock-free `ArcSwap` snapshot load (zero deep copy).
    pub fn latest_snapshot_arc(&self) -> Arc<CockpitSnapshot> {
        self.latest_bundle.load_full().snapshot.clone()
    }

    pub fn latest_snapshot(&self) -> CockpitSnapshot {
        (*self.latest_bundle.load_full().snapshot).clone()
    }

    pub async fn dispatch_priority(&self, envelope: IpcEnvelope) -> IpcResponse {
        let idem = envelope.idempotency_key.clone();
        let (tx, rx) = oneshot::channel();
        if self
            .priority_tx
            .send(ActorMsg::Command {
                envelope,
                reply: tx,
            })
            .is_err()
        {
            return error_resp(idem, "daemon_stopped", "Daemon actor channel closed");
        }
        rx.await
            .unwrap_or_else(|_| error_resp(idem, "actor_dropped", "Daemon actor dropped reply"))
    }

    pub async fn dispatch(&self, envelope: IpcEnvelope) -> IpcResponse {
        if envelope.protocol_version != PROTOCOL_VERSION {
            return error_resp(
                envelope.idempotency_key,
                "protocol_mismatch",
                &format!(
                    "expected protocol v{}, received v{}",
                    PROTOCOL_VERSION, envelope.protocol_version
                ),
            );
        }
        if matches!(
            envelope.request,
            IpcRequest::RequestStop { .. } | IpcRequest::StopTargets { .. }
        ) {
            return self.dispatch_priority(envelope).await;
        }
        match &envelope.request {
            IpcRequest::Ping => {
                return IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: envelope.idempotency_key,
                    payload: IpcPayload::Pong {
                        daemon_pid: std::process::id(),
                        ledger_version: self.schema_version,
                    },
                };
            }
            IpcRequest::GetSnapshot => {
                let mut snap = self.latest_snapshot_arc();
                let now = now_wall_s();
                if now > snap.captured_wall_s {
                    let delta = (now - snap.captured_wall_s) as u64;
                    let mut_snap = Arc::make_mut(&mut snap);
                    mut_snap.captured_wall_s = now;
                    mut_snap.ledger_age_s = mut_snap.ledger_age_s.saturating_add(delta);
                }
                return IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: envelope.idempotency_key,
                    payload: IpcPayload::Snapshot(snap),
                };
            }
            IpcRequest::RunDoctor => {
                // Read-only: a shutdown does not wait for it.
                tokio::select! {
                    biased;
                    () = self.closing() => {
                        return error_resp(envelope.idempotency_key, "shutting_down", SHUTTING_DOWN);
                    }
                    report = tokio::task::spawn_blocking(run_host_doctor) => {
                        if let Ok(report) = report {
                            self.update_doctor(report).await;
                        }
                    }
                }
                return IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: envelope.idempotency_key,
                    payload: IpcPayload::Snapshot(self.latest_snapshot_arc()),
                };
            }
            IpcRequest::SyncTelemetry | IpcRequest::SyncTelemetryWait
                if crate::collectors::CollectorConfig::from_env().disabled =>
            {
                return error_resp(
                    envelope.idempotency_key,
                    "disabled",
                    "Telemetry checks are disabled.",
                );
            }
            IpcRequest::SyncTelemetry => {
                self.trigger_sync();
                return IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: envelope.idempotency_key,
                    payload: IpcPayload::Ack {
                        message: "Live telemetry sync requested".into(),
                    },
                };
            }
            IpcRequest::RefreshColab => {
                if crate::collectors::CollectorConfig::from_env().disabled {
                    return error_resp(
                        envelope.idempotency_key,
                        "disabled",
                        "Colab checks are disabled.",
                    );
                }
                crate::collectors::collect_all_accounts(self).await;
                return IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: envelope.idempotency_key,
                    payload: IpcPayload::Snapshot(self.latest_snapshot_arc()),
                };
            }
            IpcRequest::RefreshColabAccount { profile_id } => {
                if crate::collectors::CollectorConfig::from_env().disabled {
                    return error_resp(
                        envelope.idempotency_key,
                        "disabled",
                        "Colab checks are disabled.",
                    );
                }
                if !crate::collectors::collect_single_account(self, profile_id).await {
                    return error_resp(
                        envelope.idempotency_key,
                        "account_not_found",
                        &format!("Unknown or failed Colab account refresh: {profile_id}"),
                    );
                }
                return IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: envelope.idempotency_key,
                    payload: IpcPayload::Snapshot(self.latest_snapshot_arc()),
                };
            }
            IpcRequest::SyncTelemetryWait => {
                let mut rx = self.subscribe_sync_generation();
                let before = *rx.borrow_and_update();
                self.trigger_sync();
                let generation = tokio::time::timeout(Duration::from_secs(20), async {
                    while *rx.borrow() == before {
                        if rx.changed().await.is_err() {
                            break;
                        }
                    }
                });
                // Read-only: a shutdown does not wait for it.
                let waited = tokio::select! {
                    biased;
                    () = self.closing() => {
                        return error_resp(envelope.idempotency_key, "shutting_down", SHUTTING_DOWN);
                    }
                    waited = generation => waited,
                };
                if waited.is_err() || *rx.borrow() == before {
                    return error_resp(
                        envelope.idempotency_key,
                        "timeout",
                        "Telemetry check timed out.",
                    );
                }
                return IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: envelope.idempotency_key,
                    payload: IpcPayload::Snapshot(self.latest_snapshot_arc()),
                };
            }
            IpcRequest::Search { query, limit } => {
                let snap = self.latest_snapshot_arc();
                let q = query.clone();
                let lim = (*limit).clamp(1, 50);
                let hits =
                    tokio::task::spawn_blocking(move || search_local_knowledge(&snap, &q, lim))
                        .await
                        .unwrap_or_default();
                return IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: envelope.idempotency_key,
                    payload: IpcPayload::SearchResults(hits),
                };
            }
            IpcRequest::SetActiveAgyAccount { profile_id } => {
                if !crate::collectors::CollectorConfig::from_env().disabled {
                    let sample = crate::collectors::collect_agy_quota_sample(true).await;
                    if let Ok(json) = serde_json::to_string(&sample.view) {
                        let obs = sample.view.observed_wall_s.unwrap_or_else(now_wall_s);
                        let ok = sample.view.ok;
                        self.apply_telemetry_typed(
                            TypedTelemetry::AgyQuota {
                                view: sample.view.clone(),
                                account_email_hash: sample.account_email_hash.clone(),
                            },
                            obs,
                            ok,
                            json,
                            None,
                        )
                        .await;
                    }
                    if let Some(ref email_hash) = sample.account_email_hash {
                        let pid = profile_id.clone();
                        let hash = email_hash.clone();
                        let check = self
                            .ledger_read(move |writer| writer.check_agy_account_match(&pid, &hash))
                            .await;
                        match check {
                            Ok(Ok(())) => {}
                            Ok(Err(reason)) => {
                                return error_resp(
                                    envelope.idempotency_key,
                                    "agy_account_mismatch",
                                    &reason,
                                );
                            }
                            Err(err) => {
                                return error_resp(
                                    envelope.idempotency_key,
                                    "active_agy_error",
                                    &err.to_string(),
                                );
                            }
                        }
                    }
                }
            }
            IpcRequest::RunLocalProbes => {
                // With collectors off, only the read-only host audit runs: no external program.
                if crate::collectors::CollectorConfig::from_env().disabled {
                    if let Ok(doc) = tokio::task::spawn_blocking(run_host_doctor).await {
                        self.update_doctor(doc).await;
                    }
                    return IpcResponse {
                        protocol_version: PROTOCOL_VERSION,
                        ok: true,
                        idempotency_key: envelope.idempotency_key,
                        payload: IpcPayload::Snapshot(self.latest_snapshot_arc()),
                    };
                }
                let (doc_res, g9_res, g10_res, agy_sample) = tokio::join!(
                    tokio::task::spawn_blocking(run_host_doctor),
                    tokio::task::spawn_blocking(probe_g9_zstd),
                    tokio::task::spawn_blocking(probe_g10_sqlite_vec),
                    crate::collectors::collect_agy_quota_sample(true),
                );
                let agy_view = agy_sample.view;
                if let Ok(doc) = doc_res {
                    self.update_doctor(doc).await;
                }
                if let Ok(g9) = g9_res {
                    crate::gate_verifiers::mirror_local_gate_v6(
                        self,
                        DEFAULT_PROFILE_ID,
                        g9.gate_id,
                        g9.status,
                        &g9.evidence_summary,
                        &g9.detail,
                    )
                    .await;
                    let _ = self
                        .record_gate_internal(g9.gate_id, g9.status, g9.evidence_summary, g9.detail)
                        .await;
                }
                if let Ok(g10) = g10_res {
                    crate::gate_verifiers::mirror_local_gate_v6(
                        self,
                        DEFAULT_PROFILE_ID,
                        g10.gate_id,
                        g10.status,
                        &g10.evidence_summary,
                        &g10.detail,
                    )
                    .await;
                    let _ = self
                        .record_gate_internal(
                            g10.gate_id,
                            g10.status,
                            g10.evidence_summary,
                            g10.detail,
                        )
                        .await;
                }
                let g12_status = if agy_view.ok {
                    GateStatus::Pass
                } else {
                    GateStatus::Fail
                };
                let g12_summary = if agy_view.ok {
                    format!("agy {}: {}", agy_view.cli_version, agy_view.summary_label)
                } else {
                    format!("agy {} failed", agy_view.cli_version)
                };
                let g12_detail = agy_view.error.clone().unwrap_or_else(|| {
                    format!(
                        "Unmodified agy CLI returned {} live quota buckets.",
                        agy_view.buckets.len()
                    )
                });
                crate::gate_verifiers::mirror_local_gate_v6(
                    self,
                    DEFAULT_PROFILE_ID,
                    "G12",
                    g12_status,
                    &g12_summary,
                    &g12_detail,
                )
                .await;
                let _ = self
                    .record_gate_internal("G12", g12_status, g12_summary, g12_detail)
                    .await;
                if let Ok(json) = serde_json::to_string(&agy_view) {
                    let obs = agy_view.observed_wall_s.unwrap_or_else(now_wall_s);
                    let ok = agy_view.ok;
                    let note = format!("Probe updated Agy quota: {}", agy_view.summary_label);
                    self.apply_telemetry_typed(
                        TypedTelemetry::AgyQuota {
                            view: agy_view,
                            account_email_hash: agy_sample.account_email_hash,
                        },
                        obs,
                        ok,
                        json,
                        Some(note),
                    )
                    .await;
                }
                return IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: envelope.idempotency_key,
                    payload: IpcPayload::Snapshot(self.latest_snapshot_arc()),
                };
            }
            _ => {}
        }
        self.dispatch_normal_raw(envelope).await
    }

    async fn dispatch_normal_raw(&self, envelope: IpcEnvelope) -> IpcResponse {
        let idem = envelope.idempotency_key.clone();
        let (tx, rx) = oneshot::channel();
        if self
            .normal_tx
            .send(ActorMsg::Command {
                envelope,
                reply: tx,
            })
            .await
            .is_err()
        {
            return error_resp(idem, "daemon_stopped", "Daemon actor channel closed");
        }
        rx.await
            .unwrap_or_else(|_| error_resp(idem, "actor_dropped", "Daemon actor dropped reply"))
    }

    pub(crate) async fn record_colab(&self, check: ultra_contract::ColabCheck) -> bool {
        self.record_colab_for_profile(DEFAULT_PROFILE_ID, check)
            .await
    }

    pub(crate) async fn record_colab_for_profile(
        &self,
        profile_id: &str,
        check: ultra_contract::ColabCheck,
    ) -> bool {
        self.record_observation(profile_id, check, None)
            .await
            .is_some()
    }

    pub(crate) async fn record_account_email_hash(
        &self,
        profile_id: &str,
        email_hash: &str,
    ) -> Result<(), StoreError> {
        let pid = profile_id.to_string();
        let hash = email_hash.to_string();
        self.ledger(move |writer| writer.update_account_email_hash(&pid, &hash))
            .await
    }

    /// Store one account check and what the same read showed, in one transaction. `None` if it
    /// was not saved, else whether a removed runtime appeared again.
    pub(crate) async fn record_observation(
        &self,
        profile_id: &str,
        check: ultra_contract::ColabCheck,
        reconcile: Option<ProfileReconcile>,
    ) -> Option<bool> {
        let (reply, rx) = oneshot::channel();
        self.normal_tx
            .send(ActorMsg::ColabCheck {
                profile_id: profile_id.to_string(),
                check: Box::new(check),
                reconcile: reconcile.map(Box::new),
                reply,
            })
            .await
            .ok()?;
        rx.await.ok().flatten()
    }

    pub async fn trigger_clock_tick(&self) -> Result<SleepDetection, String> {
        let (tx, rx) = oneshot::channel();
        self.priority_tx
            .send(ActorMsg::ClockTick { reply: tx })
            .map_err(|_| "Daemon closed".to_string())?;
        rx.await
            .map_err(|_| "Daemon dropped clock tick".to_string())?
    }

    pub async fn apply_telemetry(
        &self,
        source_key: &str,
        observed_wall_s: i64,
        ok: bool,
        payload_json: String,
        audit_note: Option<String>,
    ) {
        self.apply_telemetry_typed(
            TypedTelemetry::RawJson {
                source_key: source_key.to_string(),
                payload_json: payload_json.clone(),
            },
            observed_wall_s,
            ok,
            payload_json,
            audit_note,
        )
        .await;
    }

    pub async fn apply_telemetry_typed(
        &self,
        payload: TypedTelemetry,
        observed_wall_s: i64,
        ok: bool,
        payload_json: String,
        audit_note: Option<String>,
    ) {
        let (tx, rx) = oneshot::channel();
        if self
            .normal_tx
            .send(ActorMsg::ApplyTelemetry(TelemetryMsg {
                payload,
                observed_wall_s,
                ok,
                payload_json,
                audit_note,
                reply: tx,
            }))
            .await
            .is_ok()
        {
            let _ = rx.await;
        }
    }

    pub async fn update_doctor(&self, report: DoctorReport) {
        let (tx, rx) = oneshot::channel();
        if self
            .normal_tx
            .send(ActorMsg::UpdateDoctor { report, reply: tx })
            .await
            .is_ok()
        {
            let _ = rx.await;
        }
    }

    pub async fn pending_outbox(&self, limit: usize) -> Vec<PendingOutboxItem> {
        let (tx, rx) = oneshot::channel();
        if self
            .normal_tx
            .send(ActorMsg::QueryOutbox { limit, reply: tx })
            .await
            .is_err()
        {
            return Vec::new();
        }
        rx.await.unwrap_or_default()
    }

    pub async fn mark_outbox(&self, outbox_id: i64, status: OutboxStatus) {
        let (tx, rx) = oneshot::channel();
        if self
            .normal_tx
            .send(ActorMsg::MarkOutbox {
                outbox_id,
                status,
                reply: tx,
            })
            .await
            .is_ok()
        {
            let _ = rx.await;
        }
    }

    pub async fn settling_leases(&self) -> Vec<(String, i64)> {
        let (tx, rx) = oneshot::channel();
        if self
            .normal_tx
            .send(ActorMsg::QuerySettling { reply: tx })
            .await
            .is_err()
        {
            return Vec::new();
        }
        rx.await.unwrap_or_default()
    }

    pub async fn finalize_ready_settlements(&self) -> Vec<String> {
        let (tx, rx) = oneshot::channel();
        if self
            .normal_tx
            .send(ActorMsg::FinalizeReadySettlements { reply: tx })
            .await
            .is_err()
        {
            return Vec::new();
        }
        rx.await.unwrap_or_default()
    }

    pub async fn record_gate_internal(
        &self,
        gate_id: &str,
        status: GateStatus,
        evidence_summary: String,
        detail: String,
    ) -> IpcResponse {
        self.dispatch_normal_raw(IpcEnvelope {
            protocol_version: PROTOCOL_VERSION,
            idempotency_key: format!("probe-{gate_id}-{}", uuid::Uuid::new_v4()),
            caller: "daemon-probe".into(),
            request: IpcRequest::RecordGate {
                gate_id: gate_id.to_string(),
                status,
                evidence_summary,
                detail,
            },
        })
        .await
    }

    pub async fn confirm_release_internal(
        &self,
        lease_id: &str,
        confirmed_wall_s: i64,
    ) -> IpcResponse {
        self.dispatch_normal_raw(IpcEnvelope {
            protocol_version: PROTOCOL_VERSION,
            idempotency_key: format!("rel-{lease_id}-{confirmed_wall_s}"),
            caller: "outbox-worker".into(),
            request: IpcRequest::ConfirmRelease {
                lease_id: lease_id.to_string(),
                confirmed_wall_s,
            },
        })
        .await
    }

    pub async fn clear_reconciliation_internal(&self, note: &str) -> IpcResponse {
        self.dispatch_normal_raw(IpcEnvelope {
            protocol_version: PROTOCOL_VERSION,
            idempotency_key: format!("recon-clear-{}", uuid::Uuid::new_v4()),
            caller: "outbox-worker".into(),
            request: IpcRequest::ClearReconciliation {
                note: note.to_string(),
            },
        })
        .await
    }

    pub(crate) async fn record_balance_refresh_internal(
        &self,
        balance_mcu: MilliCu,
        observed_wall_s: i64,
        oldest_tranche_age_days: u16,
    ) -> IpcResponse {
        self.dispatch_normal_raw(IpcEnvelope {
            protocol_version: PROTOCOL_VERSION,
            idempotency_key: format!("bal-{observed_wall_s}-{}", uuid::Uuid::new_v4()),
            caller: "colab-usage".into(),
            request: IpcRequest::RecordBalanceRefresh {
                account_id: None,
                balance_mcu,
                observed_wall_s,
                oldest_tranche_age_days,
            },
        })
        .await
    }
}

/// The values that a person confirmed for one approval.
struct NewApprovalFields {
    kind: ApprovalKind,
    profile_id: String,
    owner_id: String,
    hardware_key: String,
    workload: WorkloadProfile,
    sleep_policy: SleepPolicy,
    diagnostic_sha256: Option<String>,
    max_ttl_s: Seconds,
    max_reservation_mcu: MilliCu,
    expires_wall_s: i64,
}

struct CommandOutcome {
    response: IpcResponse,
    mutated: bool,
    wake_outbox: bool,
    wake_settlement: bool,
}

impl CommandOutcome {
    fn unchanged(response: IpcResponse) -> Self {
        Self {
            response,
            mutated: false,
            wake_outbox: false,
            wake_settlement: false,
        }
    }

    fn mutated(response: IpcResponse) -> Self {
        Self {
            response,
            mutated: true,
            wake_outbox: false,
            wake_settlement: false,
        }
    }
}

fn handle_envelope(
    engine: &mut CockpitEngine,
    simulation: bool,
    envelope: IpcEnvelope,
    now_wall_s: i64,
    doctor: &DoctorReport,
    telemetry: &mut InMemoryTelemetry,
) -> CommandOutcome {
    if envelope.protocol_version != PROTOCOL_VERSION {
        return CommandOutcome::unchanged(error_resp(
            envelope.idempotency_key,
            "protocol_mismatch",
            &format!(
                "expected protocol v{}, received v{}",
                PROTOCOL_VERSION, envelope.protocol_version
            ),
        ));
    }
    let idem = envelope.idempotency_key;
    match envelope.request {
        IpcRequest::Ping => CommandOutcome::unchanged(IpcResponse {
            protocol_version: PROTOCOL_VERSION,
            ok: true,
            idempotency_key: idem,
            payload: IpcPayload::Pong {
                daemon_pid: std::process::id(),
                ledger_version: engine.schema_version(),
            },
        }),
        IpcRequest::GetSnapshot
        | IpcRequest::RunDoctor
        | IpcRequest::SyncTelemetry
        | IpcRequest::RefreshColab
        | IpcRequest::RefreshColabAccount { .. }
        | IpcRequest::SyncTelemetryWait
        | IpcRequest::Subscribe { .. }
        | IpcRequest::Search { .. }
        | IpcRequest::RunLocalProbes => {
            match engine.capture_snapshot_with_telemetry(
                now_wall_s,
                true,
                doctor.clone(),
                telemetry,
            ) {
                Ok(snap) => CommandOutcome::unchanged(IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: idem,
                    payload: IpcPayload::Snapshot(Arc::new(snap)),
                }),
                Err(e) => {
                    CommandOutcome::unchanged(error_resp(idem, "snapshot_error", &e.to_string()))
                }
            }
        }
        IpcRequest::RequestLease {
            account_id,
            owner_id,
            accelerator,
            ttl_s,
            tail_s,
            job_label,
            replacing_lease_id,
        } => match engine.request_lease_for_account(
            account_id.as_deref().unwrap_or(DEFAULT_PROFILE_ID),
            &idem,
            &owner_id,
            accelerator,
            ttl_s,
            tail_s,
            &job_label,
            replacing_lease_id.as_deref(),
            now_wall_s,
        ) {
            Ok((Some(lease_id), decision)) => CommandOutcome {
                response: IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: idem,
                    payload: IpcPayload::LeaseAdmitted { lease_id, decision },
                },
                mutated: true,
                wake_outbox: true,
                wake_settlement: false,
            },
            Ok((None, decision)) => CommandOutcome::mutated(IpcResponse {
                protocol_version: PROTOCOL_VERSION,
                ok: false,
                idempotency_key: idem,
                payload: IpcPayload::LeaseRejected { decision },
            }),
            Err(e) => {
                CommandOutcome::unchanged(error_resp(idem, "admission_error", &e.to_string()))
            }
        },
        request @ (IpcRequest::RequestStop { .. } | IpcRequest::StopTargets { .. }) => {
            let result = match request {
                IpcRequest::StopTargets { lease_ids, reason } => engine
                    .writer_mut()
                    .stop_targets(&idem, &lease_ids, &reason, now_wall_s)
                    .map_err(EngineError::from),
                IpcRequest::RequestStop { lease_id, reason } => {
                    engine.request_stop(&idem, lease_id.as_deref(), &reason, now_wall_s)
                }
                _ => unreachable!(),
            };
            match result {
                Ok((outcome, affected_lease_ids, outbox_ids)) => CommandOutcome {
                    wake_outbox: !outbox_ids.is_empty(),
                    wake_settlement: false,
                    mutated: true,
                    response: IpcResponse {
                        protocol_version: PROTOCOL_VERSION,
                        ok: true,
                        idempotency_key: idem,
                        payload: IpcPayload::StopAccepted {
                            outcome,
                            affected_lease_ids,
                            outbox_ids,
                        },
                    },
                },
                Err(e) => CommandOutcome::unchanged(error_resp(idem, "stop_error", &e.to_string())),
            }
        }
        IpcRequest::ConfirmRelease {
            lease_id,
            confirmed_wall_s,
        } => match engine.confirm_release(&lease_id, confirmed_wall_s) {
            Ok(()) => CommandOutcome {
                response: IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: idem,
                    payload: IpcPayload::Ack {
                        message: format!(
                            "Lease {lease_id} release confirmed; 1,200 s cooldown started"
                        ),
                    },
                },
                mutated: true,
                wake_outbox: false,
                wake_settlement: true,
            },
            Err(e) => {
                CommandOutcome::unchanged(error_resp(idem, "confirm_release_error", &e.to_string()))
            }
        },
        IpcRequest::FinalizeSettlement { lease_id } => {
            match engine.finalize_settlement(&lease_id, now_wall_s) {
                Ok(()) => CommandOutcome::mutated(IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: idem,
                    payload: IpcPayload::Ack {
                        message: format!("Lease {lease_id} settled and released"),
                    },
                }),
                Err(e) => CommandOutcome::unchanged(error_resp(
                    idem,
                    "finalize_settlement_error",
                    &e.to_string(),
                )),
            }
        }
        IpcRequest::ClearReconciliation { note } => {
            match engine.clear_reconciliation(now_wall_s, &note) {
                Ok(()) => CommandOutcome::mutated(IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: idem,
                    payload: IpcPayload::Ack {
                        message: format!("Reconciliation cleared: {note}"),
                    },
                }),
                Err(e) => CommandOutcome::unchanged(error_resp(
                    idem,
                    "clear_reconciliation_error",
                    &e.to_string(),
                )),
            }
        }
        IpcRequest::RecordBalanceRefresh {
            account_id,
            balance_mcu,
            observed_wall_s,
            oldest_tranche_age_days,
        } => {
            let pid = account_id.as_deref().unwrap_or(DEFAULT_PROFILE_ID);
            match if simulation {
                engine.record_balance_refresh_for_account(
                    pid,
                    balance_mcu,
                    observed_wall_s,
                    oldest_tranche_age_days,
                )
            } else {
                engine
                    .writer_mut()
                    .record_manual_balance_for_profile(pid, balance_mcu, observed_wall_s)
                    .map_err(EngineError::from)
            } {
                Ok(()) => CommandOutcome::mutated(IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: idem,
                    payload: IpcPayload::Ack {
                        message: format!("Manual balance saved ({pid})"),
                    },
                }),
                Err(e) => {
                    CommandOutcome::unchanged(error_resp(idem, "balance_error", &e.to_string()))
                }
            }
        }
        IpcRequest::RecordGate {
            gate_id,
            status,
            evidence_summary,
            detail,
        } => match engine.record_gate(
            &gate_id,
            status,
            None,
            &evidence_summary,
            &detail,
            now_wall_s,
        ) {
            Ok(seq) => CommandOutcome::mutated(IpcResponse {
                protocol_version: PROTOCOL_VERSION,
                ok: true,
                idempotency_key: idem,
                payload: IpcPayload::Ack {
                    message: format!("Gate {gate_id} logged at seq {seq}"),
                },
            }),
            Err(e) => CommandOutcome::unchanged(error_resp(idem, "gate_error", &e.to_string())),
        },
        IpcRequest::RecordFlowUsage {
            owner_id,
            video_delta,
            music_delta,
            note,
        } => match engine.record_flow_usage(&owner_id, video_delta, music_delta, now_wall_s, &note)
        {
            Ok(()) => CommandOutcome::mutated(IpcResponse {
                protocol_version: PROTOCOL_VERSION,
                ok: true,
                idempotency_key: idem,
                payload: IpcPayload::Ack {
                    message: format!(
                        "Recorded +{video_delta} video / +{music_delta} music for {owner_id}"
                    ),
                },
            }),
            Err(e) => {
                CommandOutcome::unchanged(error_resp(idem, "flow_usage_error", &e.to_string()))
            }
        },
        IpcRequest::RecordGcpSpend {
            account_id,
            owner_id,
            project_id,
            route,
            cost_uusd,
        } => match engine.record_gcp_spend_settled_for_account(
            account_id.as_deref().unwrap_or(DEFAULT_PROFILE_ID),
            &idem,
            &owner_id,
            &project_id,
            &route,
            cost_uusd,
            now_wall_s,
        ) {
            Ok(entry_id) => CommandOutcome::mutated(IpcResponse {
                protocol_version: PROTOCOL_VERSION,
                ok: true,
                idempotency_key: idem,
                payload: IpcPayload::Ack {
                    message: format!(
                        "Recorded {} GCP spend for {owner_id} (entry #{entry_id})",
                        cost_uusd.format_usd()
                    ),
                },
            }),
            Err(e) => {
                CommandOutcome::unchanged(error_resp(idem, "gcp_spend_error", &e.to_string()))
            }
        },
        IpcRequest::UpsertAccount {
            profile_id,
            alias,
            short_code,
            colab_auth,
            keychain_service,
            keychain_account,
            gcp_project_id,
            bq_billing_table,
            gcloud_config,
            adc_credentials_path,
            enabled,
        } => {
            let profile = AccountProfileView {
                profile_id,
                alias,
                short_code,
                display_order: 0,
                enabled,
                colab_auth,
                keychain_service,
                keychain_account,
                gcp_project_id,
                bq_billing_table,
                gcloud_config,
                adc_credentials_path,
                verified_subject_id: None,
            };
            match engine.upsert_account(&profile, now_wall_s) {
                Ok(saved) => match engine.capture_snapshot_with_telemetry(
                    now_wall_s,
                    true,
                    doctor.clone(),
                    telemetry,
                ) {
                    Ok(snap) => CommandOutcome::mutated(IpcResponse {
                        protocol_version: PROTOCOL_VERSION,
                        ok: true,
                        idempotency_key: idem,
                        payload: IpcPayload::Snapshot(Arc::new(snap)),
                    }),
                    Err(_) => CommandOutcome::mutated(IpcResponse {
                        protocol_version: PROTOCOL_VERSION,
                        ok: true,
                        idempotency_key: idem,
                        payload: IpcPayload::Ack {
                            message: format!(
                                "Saved account {} ({})",
                                saved.alias, saved.short_code
                            ),
                        },
                    }),
                },
                Err(e) => {
                    CommandOutcome::unchanged(error_resp(idem, "account_error", &e.to_string()))
                }
            }
        }
        IpcRequest::SetActiveAgyAccount { profile_id } => {
            match engine.set_active_agy_account(&profile_id, now_wall_s) {
                Ok(()) => {
                    if let Ok((active_pid, agy_map)) = engine.read_account_agy_cache() {
                        telemetry.active_agy_profile_id = active_pid;
                        telemetry.account_agy_cache = agy_map;
                        telemetry.account_agy_synced = true;
                    } else {
                        telemetry.active_agy_profile_id = Some(profile_id.clone());
                        for (pid, st) in &mut telemetry.account_agy_cache {
                            st.is_active_cli_account = *pid == profile_id;
                        }
                        telemetry
                            .account_agy_cache
                            .entry(profile_id)
                            .and_modify(|st| st.is_active_cli_account = true)
                            .or_insert(AccountAgyStatusView {
                                is_active_cli_account: true,
                                observed_wall_s: None,
                                quota: None,
                            });
                    }
                    match engine.capture_snapshot_with_telemetry(
                        now_wall_s,
                        true,
                        doctor.clone(),
                        telemetry,
                    ) {
                        Ok(snap) => CommandOutcome::mutated(IpcResponse {
                            protocol_version: PROTOCOL_VERSION,
                            ok: true,
                            idempotency_key: idem,
                            payload: IpcPayload::Snapshot(Arc::new(snap)),
                        }),
                        Err(e) => CommandOutcome::mutated(error_resp(
                            idem,
                            "snapshot_error",
                            &e.to_string(),
                        )),
                    }
                }
                Err(e) => {
                    CommandOutcome::unchanged(error_resp(idem, "active_agy_error", &e.to_string()))
                }
            }
        }
        IpcRequest::TriggerReconcile => {
            let clk = read_host_clock();
            match engine.reaper_clock_tick(&clk, 5) {
                Ok((det, affected)) => {
                    let _ = engine.auto_finalize_settled_leases(clk.wall_s);
                    CommandOutcome {
                        response: IpcResponse {
                            protocol_version: PROTOCOL_VERSION,
                            ok: true,
                            idempotency_key: idem,
                            payload: IpcPayload::Ack {
                                message: format!("Clock reconcile tick: {det:?}"),
                            },
                        },
                        mutated: true,
                        wake_outbox: !affected.is_empty(),
                        wake_settlement: false,
                    }
                }
                Err(e) => {
                    CommandOutcome::unchanged(error_resp(idem, "reconcile_error", &e.to_string()))
                }
            }
        }
    }
}

fn search_local_knowledge(snap: &CockpitSnapshot, query: &str, limit: usize) -> Vec<SearchHitView> {
    let rag_path = std::env::var_os("ULTRA_RAG_DB_PATH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| crate::default_state_dir().join("rag.db"));
    let mut hits = search_rag_db(&rag_path, query, limit);
    let needle = query.trim().to_ascii_lowercase();
    if hits.len() < limit {
        for g in &snap.gates {
            if hits.len() >= limit {
                break;
            }
            if needle.is_empty()
                || g.gate_id.to_ascii_lowercase().contains(&needle)
                || g.evidence_summary.to_ascii_lowercase().contains(&needle)
                || g.detail.to_ascii_lowercase().contains(&needle)
            {
                hits.push(SearchHitView {
                    hit_id: format!("gate:{}", g.gate_id),
                    source_repo: "cockpit-gates".into(),
                    title: format!("{} · {}", g.gate_id, g.evidence_summary),
                    snippet: g.detail.clone(),
                    rrf_score: 0.9,
                    tier: DataTier::T1Workspace,
                    provenance: Provenance::NONE,
                });
            }
        }
        for b in &snap.bench_receipts {
            if hits.len() >= limit {
                break;
            }
            if needle.is_empty()
                || b.experiment.to_ascii_lowercase().contains(&needle)
                || b.model_rev.to_ascii_lowercase().contains(&needle)
            {
                hits.push(SearchHitView {
                    hit_id: format!("bench:{}", b.receipt_id),
                    source_repo: "cockpit-bench".into(),
                    title: format!("{} ({})", b.experiment, b.model_rev),
                    snippet: format!(
                        "KL {:.4} · PPL {:+.3}% · T4 {}/{}",
                        b.kl_divergence, b.ppl_delta_pct, b.tier4_passed, b.tier4_total
                    ),
                    rrf_score: 0.85,
                    tier: DataTier::T1Workspace,
                    provenance: Provenance::NONE,
                });
            }
        }
        for e in &snap.recent_events {
            if hits.len() >= limit {
                break;
            }
            if needle.is_empty() || e.summary.to_ascii_lowercase().contains(&needle) {
                hits.push(SearchHitView {
                    hit_id: format!("event:{}", e.event_id),
                    source_repo: "cockpit-audit".into(),
                    title: e.summary.clone(),
                    snippet: format!("Event #{} ({})", e.event_id, e.severity),
                    rrf_score: 0.8,
                    tier: DataTier::T1Workspace,
                    provenance: Provenance::NONE,
                });
            }
        }
    }
    hits
}

fn error_resp(idempotency_key: String, code: &str, message: &str) -> IpcResponse {
    IpcResponse {
        protocol_version: PROTOCOL_VERSION,
        ok: false,
        idempotency_key,
        payload: IpcPayload::Error {
            code: code.to_string(),
            message: message.to_string(),
        },
    }
}
