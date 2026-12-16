//! Exclusive single-writer daemon actor loop on a pinned OS thread (`ultra-ledger-writer`),
//! priority shutdown preemption, lock-free `ArcSwap<SnapshotBundle>` read plane, and
//! simulated outbox and settlement events for in-memory tests only.

use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arc_swap::ArcSwap;
use bytes::Bytes;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use ultra_contract::shm::StatusShmWriter;
use ultra_contract::{
    AccountAgyStatusView, AccountProfileView, AgyQuotaView, CockpitSnapshot, ColabApiStatusView,
    DEFAULT_PROFILE_ID, DoctorReport, GateStatus, GcpBillingView, IpcEnvelope, IpcPayload,
    IpcRequest, IpcResponse, LiveServiceProbeView, PROTOCOL_VERSION, SearchHitView,
    encode_postcard_frame,
};
use ultra_domain::{DataTier, MilliCu, Provenance};
use ultra_engine::{CockpitEngine, EngineError, SleepDetection, read_host_clock};
use ultra_gates::probes::{probe_g9_zstd, probe_g10_sqlite_vec};
use ultra_gates::run_host_doctor;
use ultra_store::{InMemoryTelemetry, OutboxStatus, PendingOutboxItem, StoreError, search_rag_db};

/// Immutable, pre-serialized snapshot bundle swapped atomically for lock-free readers.
#[derive(Debug, Clone)]
pub struct SnapshotBundle {
    pub snapshot: Arc<CockpitSnapshot>,
    snapshot_json: OnceLock<Bytes>,
    pub ipc_snapshot_postcard: Bytes,
    pub etag: String,
}

impl SnapshotBundle {
    fn from_snapshot(snap: CockpitSnapshot) -> Arc<Self> {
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
        })
    }

    /// The unauthenticated loopback surfaces do not receive account or runtime identifiers.
    pub fn public_snapshot(&self) -> CockpitSnapshot {
        let mut public = (*self.snapshot).clone();
        if let Some(api) = &mut public.colab_api {
            api.monitor = None;
        }
        for acct in &mut public.accounts {
            acct.monitor = None;
            acct.profile.verified_subject_id = None;
            acct.profile.keychain_service.clear();
            acct.profile.keychain_account.clear();
            acct.profile.gcp_project_id = None;
            acct.profile.bq_billing_table = None;
            acct.profile.gcloud_config = None;
            acct.profile.adc_credentials_path = None;
            if let Some(api) = &mut acct.colab_api {
                api.monitor = None;
                api.project_id.clear();
            }
        }
        public
    }

    pub fn snapshot_json(&self) -> &Bytes {
        self.snapshot_json.get_or_init(|| {
            Bytes::from(
                serde_json::to_vec(&self.public_snapshot()).unwrap_or_else(|_| b"{}".to_vec()),
            )
        })
    }
}

/// Typed telemetry update payload so daemon memory never round-trips through JSON strings.
#[derive(Debug, Clone)]
pub enum TypedTelemetry {
    AgyQuota(AgyQuotaView),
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
            Self::AgyQuota(_) => "agy_quota",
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
            Self::AgyQuota(v) => mem.agy_quota = Some(v.clone()),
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

enum ActorMsg {
    Command {
        envelope: IpcEnvelope,
        reply: oneshot::Sender<IpcResponse>,
    },
    ClockTick {
        reply: oneshot::Sender<Result<SleepDetection, String>>,
    },
    ApplyTelemetry(TelemetryMsg),
    ColabCheck {
        profile_id: String,
        check: Box<ultra_contract::ColabCheck>,
        reply: oneshot::Sender<bool>,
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
    cooldown_s: u64,
}

fn now_wall_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[allow(clippy::too_many_arguments)]
fn publish_snapshot(
    engine: &mut CockpitEngine,
    now_wall_s: i64,
    doctor: &DoctorReport,
    telemetry: &InMemoryTelemetry,
    latest_bundle: &ArcSwap<SnapshotBundle>,
    snapshot_tx: &watch::Sender<CockpitSnapshot>,
    seq_tx: &watch::Sender<u64>,
    shm: Option<&StatusShmWriter>,
) {
    if let Ok(snap) =
        engine.capture_snapshot_with_telemetry(now_wall_s, true, doctor.clone(), telemetry)
    {
        let seq = snap.snapshot_seq;
        if let Some(s) = shm {
            s.publish(&snap);
        }
        let bundle = SnapshotBundle::from_snapshot(snap.clone());
        latest_bundle.store(bundle);
        let _ = snapshot_tx.send(snap);
        let _ = seq_tx.send(seq);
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
        Self::start(engine, None, true)
    }

    pub fn spawn_with_shm(
        engine: CockpitEngine,
        shm_path: Option<&Path>,
    ) -> Result<Self, EngineError> {
        Self::start(engine, shm_path, false)
    }

    fn start(
        mut engine: CockpitEngine,
        shm_path: Option<&Path>,
        simulation: bool,
    ) -> Result<Self, EngineError> {
        let shm_writer = match shm_path {
            Some(p) => Some(StatusShmWriter::open_or_create(p).map_err(|e| {
                EngineError::Store(StoreError::Io(e))
            })?),
            None => None,
        };
        let initial_clock = read_host_clock();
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
        let initial_snap = engine.capture_snapshot_with_telemetry(
            initial_clock.wall_s,
            true,
            initial_doctor.clone(),
            &initial_telemetry,
        )?;
        if let Some(ref s) = shm_writer {
            s.publish(&initial_snap);
        }
        let initial_seq = initial_snap.snapshot_seq;
        let schema_version = engine.schema_version();
        let cooldown_s = engine.policy().settle_cooldown_s.0;

        let latest_bundle = Arc::new(ArcSwap::from(SnapshotBundle::from_snapshot(
            initial_snap.clone(),
        )));
        let (snapshot_tx, snapshot_rx) = watch::channel(initial_snap);
        let (seq_tx, _seq_rx) = watch::channel(initial_seq);
        let (priority_tx, mut priority_rx) = mpsc::unbounded_channel::<ActorMsg>();
        let (normal_tx, mut normal_rx) = mpsc::channel::<ActorMsg>(128);
        let sync_notify = Arc::new(Notify::new());
        let (sync_gen_tx, _sync_gen_rx) = watch::channel(0u64);
        let outbox_notify = Arc::new(Notify::new());
        let settlement_notify = Arc::new(Notify::new());

        let writer_bundle = latest_bundle.clone();
        let writer_snap_tx = snapshot_tx.clone();
        let writer_seq_tx = seq_tx.clone();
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
                    let mut staged_msg: Option<ActorMsg> = None;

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

                        let now = read_host_clock();
                        match msg {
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
                                if matches!(
                                    res,
                                    Ok(SleepDetection::RebootDetected
                                        | SleepDetection::SleepGapDetected { .. })
                                ) {
                                    telemetry.colab_verified = false;
                                    telemetry.account_colab_verified.clear();
                                }
                                if simulation {
                                    let _ = engine.auto_finalize_settled_leases(now.wall_s);
                                }
                                publish_snapshot(
                                    &mut engine,
                                    now.wall_s,
                                    &cached_doctor,
                                    &telemetry,
                                    &writer_bundle,
                                    &writer_snap_tx,
                                    &writer_seq_tx,
                                    shm_writer.as_ref(),
                                );
                                let _ = reply.send(res);
                            }
                            ActorMsg::ColabCheck {
                                profile_id,
                                check,
                                reply,
                            } => {
                                let ok = engine
                                    .writer_mut()
                                    .record_colab_check_for_profile(&profile_id, &check)
                                    .is_ok();
                                telemetry.account_colab_verified.insert(profile_id.clone(), ok);
                                telemetry
                                    .account_colab_storage_error
                                    .insert(profile_id.clone(), !ok);
                                if profile_id == DEFAULT_PROFILE_ID {
                                    telemetry.colab_verified = ok;
                                    telemetry.colab_storage_error = !ok;
                                }
                                publish_snapshot(
                                    &mut engine,
                                    now.wall_s,
                                    &cached_doctor,
                                    &telemetry,
                                    &writer_bundle,
                                    &writer_snap_tx,
                                    &writer_seq_tx,
                                    shm_writer.as_ref(),
                                );
                                let _ = reply.send(ok);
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
                                let mut global_sql_items: Vec<(&str, i64, bool, &str, Option<&str>)> =
                                    Vec::new();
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
                                        if let TypedTelemetry::AgyQuota(ref view) = item.payload
                                            && let Ok(active_pid) = engine.upsert_active_agy_quota(
                                                item.observed_wall_s,
                                                item.ok,
                                                item.payload_json.as_str(),
                                            )
                                        {
                                            telemetry.active_agy_profile_id =
                                                Some(active_pid.clone());
                                            telemetry.account_agy_cache.insert(
                                                active_pid,
                                                AccountAgyStatusView {
                                                    is_active_cli_account: true,
                                                    observed_wall_s: view
                                                        .observed_wall_s
                                                        .or(Some(item.observed_wall_s)),
                                                    quota: Some(view.clone()),
                                                },
                                            );
                                        }
                                    }
                                }
                                let _ = engine.upsert_telemetry_batch(&global_sql_items);
                                publish_snapshot(
                                    &mut engine,
                                    now.wall_s,
                                    &cached_doctor,
                                    &telemetry,
                                    &writer_bundle,
                                    &writer_snap_tx,
                                    &writer_seq_tx,
                                    shm_writer.as_ref(),
                                );
                                for item in batch {
                                    let _ = item.reply.send(());
                                }
                            }
                            ActorMsg::UpdateDoctor { report, reply } => {
                                cached_doctor = report;
                                publish_snapshot(
                                    &mut engine,
                                    now.wall_s,
                                    &cached_doctor,
                                    &telemetry,
                                    &writer_bundle,
                                    &writer_snap_tx,
                                    &writer_seq_tx,
                                    shm_writer.as_ref(),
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
                                publish_snapshot(
                                    &mut engine,
                                    now.wall_s,
                                    &cached_doctor,
                                    &telemetry,
                                    &writer_bundle,
                                    &writer_snap_tx,
                                    &writer_seq_tx,
                                    shm_writer.as_ref(),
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
                                    publish_snapshot(
                                        &mut engine,
                                        now.wall_s,
                                        &cached_doctor,
                                        &telemetry,
                                        &writer_bundle,
                                        &writer_snap_tx,
                                        &writer_seq_tx,
                                        shm_writer.as_ref(),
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
                                    publish_snapshot(
                                        &mut engine,
                                        now.wall_s,
                                        &cached_doctor,
                                        &telemetry,
                                        &writer_bundle,
                                        &writer_snap_tx,
                                        &writer_seq_tx,
                                        shm_writer.as_ref(),
                                    );
                                }
                                let _ = reply.send(effects.response);
                            }
                        }
                    }
                });
            })
            .map_err(|e| EngineError::Store(StoreError::Io(e)))?;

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
            cooldown_s,
        })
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
                if let Ok(report) = tokio::task::spawn_blocking(run_host_doctor).await {
                    self.update_doctor(report).await;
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
                let waited = tokio::time::timeout(Duration::from_secs(20), async {
                    while *rx.borrow() == before {
                        if rx.changed().await.is_err() {
                            break;
                        }
                    }
                })
                .await;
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
                let hits = tokio::task::spawn_blocking(move || search_local_knowledge(&snap, &q, lim))
                    .await
                    .unwrap_or_default();
                return IpcResponse {
                    protocol_version: PROTOCOL_VERSION,
                    ok: true,
                    idempotency_key: envelope.idempotency_key,
                    payload: IpcPayload::SearchResults(hits),
                };
            }
            IpcRequest::RunLocalProbes => {
                let (doc_res, g9_res, g10_res, agy_view) = tokio::join!(
                    tokio::task::spawn_blocking(run_host_doctor),
                    tokio::task::spawn_blocking(probe_g9_zstd),
                    tokio::task::spawn_blocking(probe_g10_sqlite_vec),
                    crate::collectors::collect_agy_quota(),
                );
                if let Ok(doc) = doc_res {
                    self.update_doctor(doc).await;
                }
                if let Ok(g9) = g9_res {
                    let _ = self
                        .record_gate_internal(g9.gate_id, g9.status, g9.evidence_summary, g9.detail)
                        .await;
                }
                if let Ok(g10) = g10_res {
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
                let _ = self
                    .record_gate_internal("G12", g12_status, g12_summary, g12_detail)
                    .await;
                if let Ok(json) = serde_json::to_string(&agy_view) {
                    let obs = agy_view.observed_wall_s.unwrap_or_else(now_wall_s);
                    let ok = agy_view.ok;
                    let note = format!("Probe updated Agy quota: {}", agy_view.summary_label);
                    self.apply_telemetry_typed(
                        TypedTelemetry::AgyQuota(agy_view),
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
        let (reply, rx) = oneshot::channel();
        if self
            .normal_tx
            .send(ActorMsg::ColabCheck {
                profile_id: profile_id.to_string(),
                check: Box::new(check),
                reply,
            })
            .await
            .is_err()
        {
            return false;
        }
        rx.await.unwrap_or(false)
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
                Err(e) => CommandOutcome::unchanged(error_resp(
                    idem,
                    "active_agy_error",
                    &e.to_string(),
                )),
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

fn search_local_knowledge(
    snap: &CockpitSnapshot,
    query: &str,
    limit: usize,
) -> Vec<SearchHitView> {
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
