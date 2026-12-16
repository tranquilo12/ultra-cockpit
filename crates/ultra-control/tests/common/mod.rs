//! Offline harness for the v4 runtime tests: the loopback provider simulator, an in-memory
//! Keychain, a manual clock and a file-backed simulation ledger. Nothing here reaches a real host
//! or a real Keychain item.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::watch;

use ultra_contract::{
    AccountReading, CalibrationApprovalRequest, CockpitSnapshot, ColabAuth, ColabCheck,
    ColabInventory, ColabStage, ExternalRuntime, HumanAuthProof, PROTOCOL_VERSION_V4,
    PublicIpcEnvelope, PublicIpcPayload, PublicIpcRequest, PublicIpcResponse,
    RuntimeApprovalRequest, RuntimeLeaseRequest, RuntimeLeaseV4View, StopStage, StopTimelineView,
};
use ultra_domain::{
    Accelerator, AdmissionPolicy, HardwareCatalogEntry, HardwareSpecKey, LeaseState, MilliCu,
    Seconds, SleepPolicy, WorkloadProfile,
};
use ultra_engine::{ClockSample, CockpitEngine, SystemClockSource};
use ultra_provider::simulator::{self, Simulator};
use ultra_provider::{MockKeychainReader, canonical_c1_diagnostic_sha256};
use ultra_store::{
    GATE_POLICY_REV, GateEvidenceRecord, LedgerKind, LedgerWriter, OpenMode, ProviderOpKind,
    ProviderOpState, ProviderOperationRecord, RuntimeLeaseRecord, TrustedGateSource,
};
use uuid::Uuid;

use ultra_control::colab::SettlementWatcher;
use ultra_control::orchestrator::{Orchestrator, ProviderRuntime, observe_profile};
use ultra_control::reaper::Reaper;
use ultra_control::runtime::{DaemonHandle, RuntimeServices};
use ultra_control::stop_worker::StopWorker;

/// 2026-12-16 UTC.
pub const T0: i64 = 1_797_400_000;
pub const PROFILE: &str = "per";
pub const OWNER: &str = "ultra-cockpit";
pub const L4: &str = "VARIANT_GPU/L4/SHAPE_STANDARD";
/// Balance of the simulator at the start, in CU.
pub const START_CU: f64 = 742.5;

/// Time that moves only when a test says so.
pub struct ManualClock(Mutex<ClockSample>, Mutex<Option<Tripwire>>);

/// Move the clock one time, at a read after the daemon published an audit event.
struct Tripwire {
    snapshots: watch::Receiver<CockpitSnapshot>,
    event: &'static str,
    /// Reads after the event that pass before the clock moves.
    skip: u32,
    advance_s: u64,
    /// Runs one time, just before the clock moves.
    hook: Box<dyn FnOnce() + Send>,
}

impl ManualClock {
    pub fn new() -> Arc<Self> {
        Arc::new(Self(
            Mutex::new(ClockSample {
                boot_uuid: "test-boot".into(),
                uptime_ns: 1_000_000_000_000_000,
                monotonic_ns: 1_000_000_000_000_000,
                wall_s: T0,
            }),
            Mutex::new(None),
        ))
    }

    fn change(&self, wall_s: u64, awake_s: u64, continuous_s: u64) {
        let mut sample = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        sample.wall_s += wall_s as i64;
        sample.uptime_ns += awake_s * 1_000_000_000;
        sample.monotonic_ns += continuous_s * 1_000_000_000;
    }

    fn trip(&self) {
        let mut tripwire = self.1.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(wire) = tripwire.as_mut() else {
            return;
        };
        let published = wire
            .snapshots
            .borrow()
            .recent_events
            .iter()
            .any(|event| event.summary.contains(wire.event));
        if !published {
            return;
        }
        if wire.skip > 0 {
            wire.skip -= 1;
            return;
        }
        if let Some(wire) = tripwire.take() {
            (wire.hook)();
            self.advance(wire.advance_s);
        }
    }

    pub fn advance(&self, seconds: u64) {
        self.change(seconds, seconds, seconds);
    }

    /// The Mac sleeps: the awake clock stands still.
    pub fn sleep(&self, seconds: u64) {
        self.change(seconds, 0, seconds);
    }

    /// The wall clock is corrected backwards, and no time passes.
    pub fn set_back(&self, seconds: u64) {
        let mut sample = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        sample.wall_s -= seconds as i64;
    }

    /// The wall clock is set back while the Mac runs.
    pub fn advance_without_wall(&self, seconds: u64) {
        self.change(0, seconds, seconds);
    }
}

impl SystemClockSource for ManualClock {
    fn sample(&self) -> ClockSample {
        self.trip();
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

pub struct Harness {
    pub sim: Arc<Simulator>,
    pub clock: Arc<ManualClock>,
    pub keychain: Arc<MockKeychainReader>,
    pub db: PathBuf,
    pub daemon: DaemonHandle,
    /// The status page of each daemon that this harness starts. `None` writes no page.
    shm: Option<PathBuf>,
    dir: PathBuf,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn scratch() -> PathBuf {
    let dir =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("v4-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn provider(sim: &Simulator, keychain: &Arc<MockKeychainReader>) -> Arc<ProviderRuntime> {
    Arc::new(ProviderRuntime::new(sim.config(), keychain.clone()).unwrap())
}

fn open_ledger(db: &Path, wall_s: i64) -> LedgerWriter {
    LedgerWriter::open_file_with_kind(db, OpenMode::CreateOrOpen, LedgerKind::Simulation, wall_s)
        .unwrap()
}

fn spawn_daemon(
    db: &Path,
    clock: &Arc<ManualClock>,
    sim: &Simulator,
    keychain: &Arc<MockKeychainReader>,
    shm: Option<&Path>,
) -> DaemonHandle {
    let writer = open_ledger(db, clock.sample().wall_s);
    DaemonHandle::spawn_runtime(
        CockpitEngine::new(writer, AdmissionPolicy::default()),
        RuntimeServices {
            clock: clock.clone(),
            provider: Some(provider(sim, keychain)),
        },
        shm,
    )
    .unwrap()
}

impl Harness {
    /// One account with a verified identity and one successful account read.
    pub async fn start() -> Self {
        Self::start_with(|_| {}).await
    }

    /// [`Self::start`] with faults that are in place before the first account read.
    pub async fn start_with(faults: impl FnOnce(&Simulator)) -> Self {
        let sim = Arc::new(Simulator::start().await.unwrap());
        sim.set_usage(START_CU, 0.0, 0);
        faults(&sim);
        // On the manual clock, so that no test depends on the date of its run.
        sim.set_proxy_expire_wall_s(T0 + 1_000_000);
        let keychain = Arc::new(MockKeychainReader::default());
        keychain.insert(
            "google-colab-cli",
            "oauth_token",
            simulator::oauth_credential_json(),
        );
        let clock = ManualClock::new();
        let dir = scratch();
        let db = dir.join("cockpit.db");
        {
            let mut writer = open_ledger(&db, T0);
            let mut account = writer
                .list_accounts()
                .unwrap()
                .into_iter()
                .find(|a| a.profile_id == PROFILE)
                .unwrap();
            account.gcp_project_id = Some(simulator::QUOTA_PROJECT.into());
            writer.upsert_account(&account, T0).unwrap();
        }
        let daemon = spawn_daemon(&db, &clock, &sim, &keychain, None);
        observe_profile(&daemon, PROFILE).await.unwrap();
        Self {
            sim,
            clock,
            keychain,
            db,
            daemon,
            shm: None,
            dir,
        }
    }

    /// [`Self::start`] plus what a production lease on L4 needs: a calibrated rate and current
    /// G1 and G11 evidence.
    pub async fn calibrated() -> Self {
        let mut harness = Self::start().await;
        harness
            .with_ledger(|writer| {
                seed_l4_evidence(writer);
                seed_l4_eligibility(writer);
            })
            .await;
        harness
    }

    /// Stop the daemon, edit the ledger with the store API and start the daemon again.
    pub async fn with_ledger<T>(&mut self, edit: impl FnOnce(&mut LedgerWriter) -> T) -> T {
        self.daemon.shutdown().await;
        let result = {
            let mut writer = open_ledger(&self.db, self.now());
            edit(&mut writer)
        };
        self.daemon = self.spawn();
        result
    }

    /// End the daemon and start a new one on the same ledger, with this status page.
    pub async fn restart(&mut self, shm: Option<PathBuf>) {
        self.daemon.shutdown().await;
        self.shm = shm;
        self.daemon = self.spawn();
    }

    fn spawn(&self) -> DaemonHandle {
        spawn_daemon(
            &self.db,
            &self.clock,
            &self.sim,
            &self.keychain,
            self.shm.as_deref(),
        )
    }

    pub fn now(&self) -> i64 {
        self.clock.sample().wall_s
    }

    /// Move the clock by `seconds` at the first time read after `event` is committed.
    pub fn advance_after(&self, event: &'static str, seconds: u64) {
        self.advance_at(event, 0, seconds, || {});
    }

    /// Move the clock by `seconds` at time read `skip + 1` after `event` is committed, and run
    /// `hook` just before.
    pub fn advance_at(
        &self,
        event: &'static str,
        skip: u32,
        seconds: u64,
        hook: impl FnOnce() + Send + 'static,
    ) {
        *self.clock.1.lock().unwrap_or_else(PoisonError::into_inner) = Some(Tripwire {
            snapshots: self.daemon.subscribe_snapshots(),
            event,
            skip,
            advance_s: seconds,
            hook: Box::new(hook),
        });
    }

    /// Make the ledger refuse the writes that `trigger` names, also for the running daemon.
    /// `trigger` is the part of a `CREATE TRIGGER` statement before `BEGIN`.
    pub fn refuse_writes(&self, name: &str, trigger: &str) {
        ledger(self)
            .raw_connection()
            .execute_batch(&format!(
                "CREATE TRIGGER {name} {trigger} BEGIN SELECT RAISE(ABORT, 'test refuses'); END"
            ))
            .unwrap();
    }

    /// Undo [`Self::refuse_writes`].
    pub fn allow_writes(&self, name: &str) {
        ledger(self)
            .raw_connection()
            .execute_batch(&format!("DROP TRIGGER {name}"))
            .unwrap();
    }

    /// The verified Google subject of [`PROFILE`].
    pub fn subject(&self) -> String {
        verified_subject(&ledger(self))
    }

    /// Store one successful account read of [`PROFILE`] as of now, with one assignment. `None`
    /// is a read without a runtime list; a list holds the runtimes with these IDs.
    pub fn record_reading(&self, balance_mcu: i64, rate_mcu_h: i64, listed: Option<&[&str]>) {
        self.record_reading_with_assignments(balance_mcu, rate_mcu_h, 1, listed);
    }

    /// Store one successful account read of [`PROFILE`] as of now with an explicit assignment
    /// count.
    pub fn record_reading_with_assignments(
        &self,
        balance_mcu: i64,
        rate_mcu_h: i64,
        active_assignments: u32,
        listed: Option<&[&str]>,
    ) {
        let now = self.now();
        let check = ColabCheck {
            checked_wall_s: now,
            auth: ColabAuth::Oauth,
            account_id: Some(self.subject()),
            stage: ColabStage::Usage,
            issue: None,
            reading: Some(AccountReading {
                observed_wall_s: now,
                balance_mcu: MilliCu(balance_mcu),
                rate_mcu_h: MilliCu(rate_mcu_h),
                active_assignments,
            }),
            inventory: ColabInventory {
                runtimes: listed.map(|ids| {
                    ids.iter()
                        .map(|id| ExternalRuntime {
                            name: format!("runtimes/{id}"),
                            hardware: "test".into(),
                        })
                        .collect()
                }),
                ..ColabInventory::default()
            },
        };
        ledger(self)
            .record_profile_observation_and_reconcile(PROFILE, &check, None)
            .unwrap();
    }

    pub fn provider(&self) -> Arc<ProviderRuntime> {
        self.daemon.provider().unwrap()
    }

    pub fn snapshot(&self) -> CockpitSnapshot {
        self.daemon.latest_snapshot()
    }

    pub fn lease(&self, lease_id: &str) -> Option<RuntimeLeaseV4View> {
        self.snapshot()
            .runtime_leases
            .into_iter()
            .find(|l| l.lease_id == lease_id)
    }

    pub fn state(&self, lease_id: &str) -> Option<LeaseState> {
        self.lease(lease_id).map(|l| l.state)
    }

    pub fn timeline(&self, lease_id: &str) -> StopTimelineView {
        self.snapshot()
            .stop_timelines
            .into_iter()
            .find(|t| t.lease_id == lease_id)
            .unwrap()
    }

    pub fn stages(&self, lease_id: &str) -> Vec<StopStage> {
        self.timeline(lease_id)
            .events
            .iter()
            .map(|e| e.stage)
            .collect()
    }

    pub fn alert(&self) -> String {
        self.snapshot().stop_worker_alert.unwrap_or_default()
    }

    pub async fn send(&self, request: PublicIpcRequest) -> PublicIpcResponse {
        self.daemon.dispatch_v4(self.envelope(request)).await
    }

    /// A request with a fresh key and proof. Send a clone of it again to repeat it.
    pub fn envelope(&self, request: PublicIpcRequest) -> PublicIpcEnvelope {
        let human_auth = Some(HumanAuthProof {
            policy_nonce: Uuid::new_v4().to_string(),
            canonical_request_sha256: request.canonical_request_hash().unwrap(),
            authenticated_wall_s: self.now(),
            biometry_or_passcode: "test".into(),
        });
        PublicIpcEnvelope {
            protocol_version: PROTOCOL_VERSION_V4,
            idempotency_key: Uuid::new_v4().to_string(),
            caller: "test".into(),
            human_auth,
            request,
        }
    }

    pub async fn approve_runtime(&self, ttl_s: u64) -> String {
        let response = self
            .send(PublicIpcRequest::ApproveRuntime(RuntimeApprovalRequest {
                profile_id: PROFILE.into(),
                owner_id: OWNER.into(),
                hardware_key: L4.into(),
                workload: WorkloadProfile::InteractiveCompute,
                sleep_policy: SleepPolicy::StopOnSleep,
                max_ttl_s: Seconds(ttl_s),
                max_reservation_mcu: MilliCu(30_000),
                expires_wall_s: self.now() + 3_600,
            }))
            .await;
        match response.payload {
            PublicIpcPayload::ApprovalIssued(view) => view.approval_id,
            other => panic!("no approval: {other:?}"),
        }
    }

    pub fn runtime_request(approval_id: &str, ttl_s: u64) -> PublicIpcRequest {
        PublicIpcRequest::RequestRuntime(RuntimeLeaseRequest {
            profile_id: PROFILE.into(),
            owner_id: OWNER.into(),
            hardware_key: L4.into(),
            workload: WorkloadProfile::InteractiveCompute,
            sleep_policy: SleepPolicy::StopOnSleep,
            ttl_s: Seconds(ttl_s),
            tail_s: None,
            job_label: "integration test".into(),
            approval_id: Some(approval_id.into()),
            replacing_lease_id: None,
        })
    }

    /// An admitted lease whose create is not yet sent.
    pub async fn reserved_lease(&self, ttl_s: u64) -> String {
        let approval = self.approve_runtime(ttl_s).await;
        let response = self.send(Self::runtime_request(&approval, ttl_s)).await;
        admitted(response)
    }

    /// An admitted lease whose runtime passed G4.
    pub async fn active_lease(&self, ttl_s: u64) -> String {
        let lease = self.reserved_lease(ttl_s).await;
        self.orchestrator().step().await;
        assert_eq!(self.state(&lease), Some(LeaseState::Active));
        lease
    }

    pub async fn approve_calibration(&self) -> String {
        let response = self
            .send(PublicIpcRequest::ApproveCalibration(
                CalibrationApprovalRequest {
                    profile_id: PROFILE.into(),
                    owner_id: OWNER.into(),
                    hardware_key: L4.into(),
                    diagnostic_sha256: canonical_c1_diagnostic_sha256(),
                    max_ttl_s: Seconds(1_200),
                    max_reservation_mcu: MilliCu(33_000),
                    expires_wall_s: self.now() + 3_600,
                },
            ))
            .await;
        match response.payload {
            PublicIpcPayload::ApprovalIssued(view) => view.approval_id,
            other => panic!("no approval: {other:?}"),
        }
    }

    pub async fn start_calibration(&self, approval_id: &str) -> PublicIpcResponse {
        self.send(PublicIpcRequest::StartCalibration {
            approval_id: approval_id.into(),
            profile_id: PROFILE.into(),
            ttl_s: Seconds(1_200),
            diagnostic_sha256: canonical_c1_diagnostic_sha256(),
        })
        .await
    }

    pub async fn stop(&self, lease_id: &str) -> PublicIpcResponse {
        self.send(PublicIpcRequest::StopSelected {
            lease_ids: vec![lease_id.into()],
            reason: "test".into(),
        })
        .await
    }

    pub fn orchestrator(&self) -> Orchestrator {
        Orchestrator::new(self.daemon.clone())
    }

    pub fn stop_worker(&self) -> StopWorker {
        StopWorker::new(self.daemon.clone()).unwrap().unwrap()
    }

    pub fn reaper(&self) -> Reaper {
        Reaper::default()
    }

    /// Run the settlement watcher until it has nothing more to do: one pass reads the account and
    /// the next settles.
    pub async fn settle(&self) -> Vec<String> {
        let mut watcher = SettlementWatcher::default();
        let mut released = Vec::new();
        for _ in 0..3 {
            released.extend(watcher.step(&self.daemon).await);
        }
        released
    }
}

pub fn admitted(response: PublicIpcResponse) -> String {
    match response.payload {
        PublicIpcPayload::RuntimeAdmitted { lease_id, decision } => {
            assert!(decision.allowed, "{:?}", decision.reasons);
            lease_id
        }
        other => panic!("not admitted: {other:?}"),
    }
}

pub fn verified_subject(writer: &LedgerWriter) -> String {
    writer
        .list_accounts()
        .unwrap()
        .into_iter()
        .find(|a| a.profile_id == PROFILE)
        .and_then(|a| a.verified_subject_id)
        .unwrap()
}

/// The account of [`PROFILE`] can start L4, as an account read of it says.
pub fn seed_l4_eligibility(writer: &mut LedgerWriter) {
    let subject = verified_subject(writer);
    writer
        .upsert_account_hardware_eligibility(
            PROFILE,
            &subject,
            &[(HardwareSpecKey::from_accelerator(Accelerator::L4Ada), true)],
            T0,
        )
        .unwrap();
}

/// A calibrated L4 rate and current G1 and G11 evidence for the verified subject.
pub fn seed_l4_evidence(writer: &mut LedgerWriter) {
    let subject = verified_subject(writer);
    let key = HardwareSpecKey::from_accelerator(Accelerator::L4Ada);
    writer
        .upsert_hardware_catalog(
            &HardwareCatalogEntry::new(key, true, Some((MilliCu(2_977), T0)), Some(23_034)),
            T0,
        )
        .unwrap();
    for gate_id in ["G1", "G11"] {
        writer
            .record_gate_evidence_v6(&GateEvidenceRecord {
                profile_id: PROFILE,
                gate_id,
                status: ultra_contract::GateStatus::Pass,
                tail_s_unlocked: None,
                evidence_summary: "seeded",
                detail: "test",
                verified_wall_s: T0,
                verified_subject_id: &subject,
                hardware_key: Some(L4),
                image_version: None,
                policy_rev: GATE_POLICY_REV,
                expires_wall_s: Some(T0 + 86_400),
                evidence_hash: "seeded",
                source: TrustedGateSource::DaemonInternal,
            })
            .unwrap();
    }
}

/// A second connection to the ledger of a running daemon.
pub fn ledger(harness: &Harness) -> LedgerWriter {
    LedgerWriter::open_file_with_kind(
        &harness.db,
        OpenMode::ExistingOnly,
        LedgerKind::Simulation,
        harness.now(),
    )
    .unwrap()
}

pub fn record(harness: &Harness, lease: &str) -> RuntimeLeaseRecord {
    ledger(harness).runtime_lease(lease).unwrap()
}

pub fn text(harness: &Harness, sql: &str) -> Vec<String> {
    let writer = ledger(harness);
    let mut statement = writer.raw_connection().prepare(sql).unwrap();
    statement
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// An admitted L4 lease that keeps running over a sleep.
pub async fn keep_running_lease(harness: &Harness) -> String {
    let approval = harness
        .send(PublicIpcRequest::ApproveRuntime(RuntimeApprovalRequest {
            profile_id: PROFILE.into(),
            owner_id: OWNER.into(),
            hardware_key: L4.into(),
            workload: WorkloadProfile::InteractiveCompute,
            sleep_policy: SleepPolicy::KeepRunning,
            max_ttl_s: Seconds(3_600),
            max_reservation_mcu: MilliCu(30_000),
            expires_wall_s: harness.now() + 3_600,
        }))
        .await;
    let PublicIpcPayload::ApprovalIssued(view) = approval.payload else {
        panic!("no approval: {approval:?}");
    };
    admitted(
        harness
            .send(PublicIpcRequest::RequestRuntime(RuntimeLeaseRequest {
                profile_id: PROFILE.into(),
                owner_id: OWNER.into(),
                hardware_key: L4.into(),
                workload: WorkloadProfile::InteractiveCompute,
                sleep_policy: SleepPolicy::KeepRunning,
                ttl_s: Seconds(3_600),
                tail_s: None,
                job_label: "keep running".into(),
                approval_id: Some(view.approval_id),
                replacing_lease_id: None,
            }))
            .await,
    )
}

/// A TPU lease of the same account that no create request names yet.
pub fn seed_unsent_tpu_lease(writer: &mut LedgerWriter) {
    let subject = writer
        .list_accounts()
        .unwrap()
        .into_iter()
        .find(|a| a.profile_id == PROFILE)
        .and_then(|a| a.verified_subject_id)
        .unwrap();
    writer
        .raw_connection()
        .execute(
            &format!(
                "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator,
                    state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s,
                    job_label, profile_id, verified_subject_id, hardware_key, deadline_wall_s)
                 VALUES ('tpu', 'tpu', '{OWNER}', 'TPU', 'TPU v5e-1', 'RESERVED', 3554, 3600,
                    960, 7000, {T0}, 'test', '{PROFILE}', '{subject}',
                    'VARIANT_TPU/V5E1/SHAPE_STANDARD', {})",
                T0 + 3_600
            ),
            [],
        )
        .unwrap();
}

/// [`seed_unsent_tpu_lease`], sighted and active with `runtime`.
pub fn seed_active_tpu_lease(writer: &mut LedgerWriter, runtime: &str) {
    seed_unsent_tpu_lease(writer);
    writer
        .record_provider_operation(&ProviderOperationRecord {
            lease_id: "tpu",
            op_kind: ProviderOpKind::Create,
            request_id: "00000000-0000-4000-8000-000000000001",
            runtime_id: runtime,
            operation_name: None,
            state: ProviderOpState::Intent,
            http_status: None,
            wall_s: T0,
        })
        .unwrap();
    writer.begin_create_send("tpu", T0, 0).unwrap();
    writer
        .record_runtime_observed(
            "tpu",
            &ultra_store::ObservedRuntime {
                runtime_id: runtime.into(),
                hardware_key: "VARIANT_TPU/V5E1/SHAPE_STANDARD".into(),
                image_version: Some("sim-image-1".into()),
                wall_s: T0,
                read_removal_seq: 0,
            },
        )
        .unwrap();
    writer
        .mark_runtime_active("tpu", Some("sim-image-1"), T0)
        .unwrap();
}

pub const TPU_RUNTIME: &str = "uc-fedcba9876543210fedcba9876543210";
