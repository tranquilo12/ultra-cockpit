//! Offline harness for the v4 runtime tests: the loopback provider simulator, an in-memory
//! Keychain, a manual clock and a file-backed simulation ledger. Nothing here reaches a real host
//! or a real Keychain item.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::watch;

use ultra_contract::{
    CalibrationApprovalRequest, CockpitSnapshot, HumanAuthProof, PROTOCOL_VERSION_V4,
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
    GATE_POLICY_REV, GateEvidenceRecord, LedgerKind, LedgerWriter, OpenMode, TrustedGateSource,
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

/// Move the clock one time, at the first read after the daemon published an audit event.
struct Tripwire {
    snapshots: watch::Receiver<CockpitSnapshot>,
    event: &'static str,
    advance_s: u64,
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
        let due = tripwire.as_ref().is_some_and(|wire| {
            let snapshot = wire.snapshots.borrow();
            snapshot
                .recent_events
                .iter()
                .any(|event| event.summary.contains(wire.event))
        });
        if due && let Some(wire) = tripwire.take() {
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
    pub sim: Simulator,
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
        let sim = Simulator::start().await.unwrap();
        sim.set_usage(START_CU, 0.0, 0);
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
        harness.with_ledger(seed_l4_evidence).await;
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
        *self.clock.1.lock().unwrap_or_else(PoisonError::into_inner) = Some(Tripwire {
            snapshots: self.daemon.subscribe_snapshots(),
            event,
            advance_s: seconds,
        });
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
        let human_auth = Some(HumanAuthProof {
            policy_nonce: Uuid::new_v4().to_string(),
            canonical_request_sha256: request.canonical_request_hash().unwrap(),
            authenticated_wall_s: self.now(),
            biometry_or_passcode: "test".into(),
        });
        self.daemon
            .dispatch_v4(PublicIpcEnvelope {
                protocol_version: PROTOCOL_VERSION_V4,
                idempotency_key: Uuid::new_v4().to_string(),
                caller: "test".into(),
                human_auth,
                request,
            })
            .await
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

/// A calibrated L4 rate and current G1 and G11 evidence for the verified subject.
pub fn seed_l4_evidence(writer: &mut LedgerWriter) {
    let subject = writer
        .list_accounts()
        .unwrap()
        .into_iter()
        .find(|a| a.profile_id == PROFILE)
        .and_then(|a| a.verified_subject_id)
        .unwrap();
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
