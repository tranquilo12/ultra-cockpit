//! Release 2.0 end-to-end journeys A, F, H and I, offline.
//!
//! Each journey drives the real components together: the daemon actor, the Unix-socket server with
//! its trust tiers, the orchestrator, the stop worker, the settlement watcher, the reaper, the
//! power monitor, the loopback Jupyter proxy, the v3 status page and the three loopback HTTP
//! routers. Only the edges are replaced: the loopback provider simulator, an in-memory Keychain,
//! a manual clock, a mock code-signature verifier and a mock power backend. The routers listen on
//! ephemeral ports, never on 4010 to 4012.
#![cfg(target_os = "macos")]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use common::{Harness, L4, OWNER, PROFILE, T0, admitted};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::watch;
use tokio::time::timeout;
use ultra_contract::shm::{StatusShmCopy, StatusShmReader};
use ultra_contract::{
    AccountUpsertRequest, ApprovalKind, CalibrationApprovalRequest, ColabAuth, ColabCheck,
    ColabInventory, ColabStage, GateStatus, HumanAuthProof, IpcEnvelope, IpcPayload, IpcRequest,
    IpcResponse, KillOutcome, PROTOCOL_VERSION, PROTOCOL_VERSION_V4, PublicIpcEnvelope,
    PublicIpcPayload, PublicIpcRequest, PublicIpcResponse, RuntimeApprovalRequest,
    RuntimeConnectionView, RuntimeLeaseRequest, SettlementRecordView, StopStage,
};
use ultra_control::ipc::serve_unix_ipc_with_verifier;
use ultra_control::orchestrator::observe_profile;
use ultra_control::peer_auth::{AuditToken, PeerAuthError, PeerVerifier, SignedPeer};
use ultra_control::power::{PowerActionHandler, PowerBackend, PowerEvent, PowerMonitor};
use ultra_control::pwa::{HttpControlState, live_router, mcp_router, pwa_router};
use ultra_control::runtime::DaemonHandle;
use ultra_domain::{
    Accelerator, LeaseState, MicroUsd, MilliCu, Seconds, SleepPolicy, WorkloadProfile,
};
use ultra_provider::simulator::{self, Fault, KernelScript, PROXY_TOKEN, Route};
use ultra_provider::{
    CANONICAL_C1_DIAGNOSTIC_SCRIPT, ColabTerminator, ProxyWebSocket, ProxyWsMessage, Terminator,
    canonical_c1_diagnostic_sha256,
};
use ultra_store::{LedgerKind, LedgerWriter, OpenMode};
use uuid::Uuid;

const LSC: &str = "lsc";
/// The Google subjects that the simulator issues tokens for.
const PER_SUBJECT: &str = "sim-subject-alpha";
const LSC_SUBJECT: &str = "sim-subject-beta";
const LIMIT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------
// The socket server and its callers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Signature {
    Menubar,
    Cli,
    Unsigned,
}

struct MockVerifier(Mutex<Signature>);

impl PeerVerifier for MockVerifier {
    fn identify(&self, _token: &AuditToken) -> Result<SignedPeer, PeerAuthError> {
        match *self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            Signature::Menubar => Ok(SignedPeer::Menubar),
            Signature::Cli => Ok(SignedPeer::Cli),
            // The status of Security.framework for a program with no signature.
            Signature::Unsigned => Err(PeerAuthError::Rejected { status: -67_062 }),
        }
    }
}

/// The IPC socket of one daemon, with the trust tiers that `ultra-daemon` enforces.
struct Socket {
    path: PathBuf,
    dir: PathBuf,
    verifier: Arc<MockVerifier>,
    stop: watch::Sender<bool>,
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Socket {
    async fn serve(daemon: &DaemonHandle) -> Self {
        // `sun_path` holds 104 bytes, and the Cargo target folder of a worktree can be longer.
        let name = Uuid::new_v4().simple().to_string();
        let dir = std::env::temp_dir().join(format!("uj-{}", &name[..8]));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("d.sock");
        let verifier = Arc::new(MockVerifier(Mutex::new(Signature::Menubar)));
        let (stop, shutdown) = watch::channel(false);
        let (server_path, handle, peers) = (path.clone(), daemon.clone(), verifier.clone());
        tokio::spawn(async move {
            serve_unix_ipc_with_verifier(&server_path, handle, shutdown, peers).await
        });
        for _ in 0..500 {
            if UnixStream::connect(&path).await.is_ok() {
                return Self {
                    path,
                    dir,
                    verifier,
                    stop,
                };
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the socket server did not start");
    }

    fn sign_as(&self, signature: Signature) {
        *self
            .verifier
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = signature;
    }

    /// One JSON line out and one back.
    async fn call<Q: Serialize, R: DeserializeOwned>(&self, request: &Q) -> R {
        let mut stream = BufReader::new(UnixStream::connect(&self.path).await.unwrap());
        let mut line = serde_json::to_vec(request).unwrap();
        line.push(b'\n');
        stream.write_all(&line).await.unwrap();
        let mut reply = String::new();
        timeout(LIMIT, stream.read_line(&mut reply))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&reply).unwrap()
    }
}

/// A harness whose daemon writes a status page and serves its socket.
struct World {
    harness: Harness,
    socket: Socket,
    shm: PathBuf,
}

impl World {
    async fn start() -> Self {
        Self::around(Harness::start().await).await
    }

    /// With a calibrated L4 rate and current G1 and G11 evidence for `per`.
    async fn calibrated() -> Self {
        Self::around(Harness::calibrated().await).await
    }

    async fn around(mut harness: Harness) -> Self {
        let shm = harness.db.with_file_name("status.shm");
        harness.restart(Some(shm.clone())).await;
        let socket = Socket::serve(&harness.daemon).await;
        Self {
            harness,
            socket,
            shm,
        }
    }

    /// Restart the daemon and serve its new handle.
    async fn restart(&mut self) {
        self.harness.restart(Some(self.shm.clone())).await;
        self.socket = Socket::serve(&self.harness.daemon).await;
    }

    fn status_page(&self) -> StatusShmCopy {
        StatusShmReader::open_ro(&self.shm)
            .unwrap()
            .read_consistent()
            .unwrap()
    }

    async fn send(
        &self,
        request: PublicIpcRequest,
        human_auth: Option<HumanAuthProof>,
    ) -> PublicIpcResponse {
        self.socket
            .call(&PublicIpcEnvelope {
                protocol_version: PROTOCOL_VERSION_V4,
                idempotency_key: Uuid::new_v4().to_string(),
                caller: "journey".into(),
                human_auth,
                request,
            })
            .await
    }

    /// A request with no Touch ID proof: a stop, a launch or a connect.
    async fn request(&self, request: PublicIpcRequest) -> PublicIpcResponse {
        self.send(request, None).await
    }

    /// A request that carries the Touch ID proof for exactly its values.
    async fn approved(&self, request: PublicIpcRequest) -> PublicIpcResponse {
        let proof = HumanAuthProof {
            policy_nonce: Uuid::new_v4().to_string(),
            canonical_request_sha256: request.canonical_request_hash().unwrap(),
            authenticated_wall_s: self.harness.now(),
            biometry_or_passcode: "touch_id_or_passcode".into(),
        };
        self.send(request, Some(proof)).await
    }

    async fn approval(&self, request: PublicIpcRequest) -> String {
        match self.approved(request).await.payload {
            PublicIpcPayload::ApprovalIssued(view) => view.approval_id,
            other => panic!("no approval: {other:?}"),
        }
    }

    fn calibration_approval(
        &self,
        profile: &str,
        ttl_s: u64,
        ceiling: i64,
        sha256: String,
    ) -> PublicIpcRequest {
        PublicIpcRequest::ApproveCalibration(CalibrationApprovalRequest {
            profile_id: profile.into(),
            owner_id: OWNER.into(),
            hardware_key: L4.into(),
            diagnostic_sha256: sha256,
            max_ttl_s: Seconds(ttl_s),
            max_reservation_mcu: MilliCu(ceiling),
            expires_wall_s: self.harness.now() + 3_600,
        })
    }

    /// Approve C1 for `profile` within its bounds.
    async fn approve_c1(&self, profile: &str) -> String {
        let request =
            self.calibration_approval(profile, 1_200, 33_000, canonical_c1_diagnostic_sha256());
        self.approval(request).await
    }

    async fn start_c1(&self, profile: &str, approval_id: &str) -> PublicIpcResponse {
        self.approved(PublicIpcRequest::StartCalibration {
            approval_id: approval_id.into(),
            profile_id: profile.into(),
            ttl_s: Seconds(1_200),
            diagnostic_sha256: canonical_c1_diagnostic_sha256(),
        })
        .await
    }

    fn runtime_approval(&self, sleep_policy: SleepPolicy) -> PublicIpcRequest {
        PublicIpcRequest::ApproveRuntime(RuntimeApprovalRequest {
            profile_id: PROFILE.into(),
            owner_id: OWNER.into(),
            hardware_key: L4.into(),
            workload: WorkloadProfile::InteractiveCompute,
            sleep_policy,
            max_ttl_s: Seconds(3_600),
            max_reservation_mcu: MilliCu(30_000),
            expires_wall_s: self.harness.now() + 3_600,
        })
    }

    fn launch(sleep_policy: SleepPolicy, approval_id: &str) -> PublicIpcRequest {
        PublicIpcRequest::RequestRuntime(RuntimeLeaseRequest {
            profile_id: PROFILE.into(),
            owner_id: OWNER.into(),
            hardware_key: L4.into(),
            workload: WorkloadProfile::InteractiveCompute,
            sleep_policy,
            ttl_s: Seconds(3_600),
            tail_s: None,
            job_label: "journey".into(),
            approval_id: Some(approval_id.into()),
            replacing_lease_id: None,
        })
    }

    /// Approve with Touch ID, launch and wait for the G4 probe.
    async fn active_lease(&self, sleep_policy: SleepPolicy) -> String {
        let approval = self.approval(self.runtime_approval(sleep_policy)).await;
        let lease = admitted(self.request(Self::launch(sleep_policy, &approval)).await);
        self.harness.orchestrator().step().await;
        assert_eq!(self.harness.state(&lease), Some(LeaseState::Active));
        lease
    }

    async fn stop(&self, lease: &str) -> PublicIpcResponse {
        self.request(PublicIpcRequest::StopSelected {
            lease_ids: vec![lease.into()],
            reason: "journey".into(),
        })
        .await
    }

    async fn connect(&self, lease: &str) -> RuntimeConnectionView {
        let response = self
            .request(PublicIpcRequest::ConnectRuntime {
                lease_id: lease.into(),
            })
            .await;
        match response.payload {
            PublicIpcPayload::ConnectionReady(view) => view,
            other => panic!("no connection: {other:?}"),
        }
    }

    /// Remove the stopped runtime, wait out the cooldown and settle against `balance_cu`.
    async fn finish_stop(&self, lease: &str, balance_cu: f64) {
        self.harness.clock.advance(2);
        self.harness.stop_worker().step().await;
        assert_eq!(self.harness.state(lease), Some(LeaseState::Settling));
        self.harness.clock.advance(1_200);
        self.harness.sim.set_usage(balance_cu, 0.0, 0);
        assert_eq!(self.harness.settle().await, [lease.to_string()]);
    }

    fn settlement(&self, lease: &str) -> SettlementRecordView {
        self.harness
            .snapshot()
            .settlements
            .into_iter()
            .find(|s| s.lease_id == lease)
            .unwrap()
    }

    /// The second account signs in with its own Keychain item as `subject`.
    async fn enroll_lsc(&mut self, subject: &str) {
        self.harness.keychain.insert(
            "ultra-cockpit.colab",
            LSC,
            simulator::oauth_credential_json(),
        );
        let now = self.harness.now();
        self.harness
            .with_ledger(move |writer| {
                let mut account = writer
                    .list_accounts()
                    .unwrap()
                    .into_iter()
                    .find(|a| a.profile_id == LSC)
                    .unwrap();
                account.gcp_project_id = Some(simulator::QUOTA_PROJECT.into());
                writer.upsert_account(&account, now).unwrap();
            })
            .await;
        // The daemon restarted, so each profile signs in again. The simulator gives a token the
        // subject that is current when it issues it.
        self.harness.sim.set_subject(PER_SUBJECT);
        observe_profile(&self.harness.daemon, PROFILE)
            .await
            .unwrap();
        self.harness.sim.set_subject(subject);
        observe_profile(&self.harness.daemon, LSC).await.unwrap();
        self.harness.sim.set_subject(PER_SUBJECT);
        self.socket = Socket::serve(&self.harness.daemon).await;
    }
}

// ---------------------------------------------------------------------------
// HTTP and WebSocket clients
// ---------------------------------------------------------------------------

/// The three routers that `ultra-daemon` binds to 4010, 4011 and 4012.
struct Surfaces {
    live: String,
    mcp: String,
    pwa: String,
}

async fn surfaces(daemon: &DaemonHandle) -> Surfaces {
    async fn serve(router: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        origin
    }
    let state = HttpControlState::new(daemon.clone(), "operator-token".into());
    Surfaces {
        live: serve(live_router(state.clone())).await,
        mcp: serve(mcp_router(state.clone())).await,
        pwa: serve(pwa_router(state)).await,
    }
}

/// One TCP connection per request, so that a closed listener shows at once.
fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .timeout(LIMIT)
        .build()
        .unwrap()
}

async fn mcp_call(surfaces: &Surfaces, tool: &str, arguments: Value) -> (u16, Value) {
    let response = http()
        .post(format!("{}/mcp", surfaces.mcp))
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                      "params": {"name": tool, "arguments": arguments}}))
        .send()
        .await
        .unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}

async fn create_kernel(view: &RuntimeConnectionView) -> String {
    let response = http()
        .post(format!("{}/api/kernels", view.loopback_url))
        .json(&json!({"name": "python3"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 201);
    response.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn open_socket(view: &RuntimeConnectionView, kernel: &str) -> ProxyWebSocket {
    let base = view.loopback_url.replacen("http", "ws", 1);
    ProxyWebSocket::connect_loopback(&format!("{base}/api/kernels/{kernel}/channels"))
        .await
        .unwrap()
}

/// Run `code` and return its standard output.
async fn execute(socket: &mut ProxyWebSocket, code: &str) -> String {
    let id = Uuid::new_v4().simple().to_string();
    let request = json!({
        "header": {"msg_id": id, "msg_type": "execute_request", "version": "5.3"},
        "parent_header": {},
        "metadata": {},
        "content": {"code": code, "silent": false},
        "channel": "shell",
    });
    socket
        .send(ProxyWsMessage::Text(request.to_string()))
        .await
        .unwrap();
    let (mut stdout, mut replied, mut idle) = (String::new(), false, false);
    while !(replied && idle) {
        let frame = timeout(LIMIT, socket.recv()).await.unwrap().unwrap();
        let Some(ProxyWsMessage::Text(text)) = frame else {
            panic!("unexpected frame: {frame:?}");
        };
        let message: Value = serde_json::from_str(&text).unwrap();
        if message["parent_header"]["msg_id"] != id.as_str() {
            continue;
        }
        match message["header"]["msg_type"].as_str() {
            Some("stream") => stdout.push_str(message["content"]["text"].as_str().unwrap()),
            Some("execute_reply") => replied = true,
            Some("status") => idle = message["content"]["execution_state"] == "idle",
            _ => {}
        }
    }
    stdout
}

/// The proxy gives nothing more: the listener is gone, or it refuses the request.
async fn assert_shut(view: &RuntimeConnectionView) {
    let url = format!("{}/api/kernels", view.loopback_url);
    match http().post(&url).body("{}").send().await {
        Ok(reply) => assert!(matches!(reply.status().as_u16(), 401 | 403), "{url}"),
        Err(error) => assert!(!error.is_timeout(), "{url} did not answer"),
    }
}

fn error_code(response: &PublicIpcResponse) -> String {
    match &response.payload {
        PublicIpcPayload::Error { code, .. } => code.clone(),
        other => panic!("not an error: {other:?}"),
    }
}

fn ledger_bytes(db: &Path) -> Vec<u8> {
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    let mut bytes = std::fs::read(db).unwrap();
    bytes.extend(std::fs::read(wal).unwrap_or_default());
    bytes
}

/// A second connection to the ledger, for a value that no view shows.
fn ledger_text(db: &Path, sql: &str) -> String {
    LedgerWriter::open_file_with_kind(db, OpenMode::ExistingOnly, LedgerKind::Simulation, T0)
        .unwrap()
        .raw_connection()
        .query_row(sql, [], |row| row.get(0))
        .unwrap()
}

/// The newest evidence of a gate that admission reads, as `status source`. The `gates` list of the
/// snapshot does not show it: it reads the older table that only v3 and the doctor write.
fn evidence(harness: &Harness, gate: &str) -> String {
    ledger_text(
        &harness.db,
        &format!(
            "SELECT COALESCE((SELECT status || ' ' || source FROM account_gate_audit_seq
                 WHERE profile_id = '{PROFILE}' AND gate_id = '{gate}'
                 ORDER BY seq DESC LIMIT 1), 'NONE')"
        ),
    )
}

fn gate(harness: &Harness, id: &str) -> Option<GateStatus> {
    harness
        .snapshot()
        .gates
        .iter()
        .find(|g| g.gate_id == id)
        .map(|g| g.status)
}

fn l4_rate(harness: &Harness) -> (bool, Option<MilliCu>) {
    let item = harness
        .snapshot()
        .hardware_catalog
        .into_iter()
        .find(|item| item.hardware_key == L4)
        .unwrap();
    (item.allocatable, item.calibrated_rate_mcu_h)
}

// ---------------------------------------------------------------------------
// Journey A: calibration, launch, loopback proxy, emergency stop, settlement
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journey_a_calibrate_launch_connect_stop_and_settle() {
    let world = World::start().await;
    let harness = &world.harness;
    let surfaces = surfaces(&harness.daemon).await;

    // A new account has no measured rate and no gate, so no production launch is possible.
    assert_eq!(l4_rate(harness), (false, None));
    for id in ["G1", "G4", "G11"] {
        assert_eq!(evidence(harness, id), "NONE", "{id}");
    }

    // C1 is bounded. Each request beyond a bound gets no approval.
    let sha256 = canonical_c1_diagnostic_sha256();
    for request in [
        world.calibration_approval(PROFILE, 1_200, 33_001, sha256.clone()),
        world.calibration_approval(PROFILE, 1_201, 33_000, sha256.clone()),
        world.calibration_approval(PROFILE, 1_200, 33_000, "0".repeat(64)),
    ] {
        assert_eq!(error_code(&world.approved(request).await), "rejected");
    }
    assert!(harness.snapshot().pending_approvals.is_empty());

    let approval = world.approve_c1(PROFILE).await;
    let c1 = admitted(world.start_c1(PROFILE, &approval).await);
    let view = harness.lease(&c1).unwrap();
    assert_eq!(view.workload, WorkloadProfile::Calibration);
    assert_eq!(view.reserved_mcu, MilliCu(33_000));
    assert_eq!(view.rate_max_mcu_h, MilliCu(18_000));
    assert_eq!(view.ttl_s, Seconds(1_200));

    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    assert_eq!(harness.state(&c1), Some(LeaseState::Active));
    // The one program that C1 runs is the program that the approval names by its SHA-256.
    assert_eq!(
        harness.sim.executed_code(),
        [CANONICAL_C1_DIAGNOSTIC_SCRIPT]
    );
    assert_eq!(evidence(harness, "G4"), "PASS CALIBRATION_EXECUTOR");
    let refused_connect = world
        .request(PublicIpcRequest::ConnectRuntime {
            lease_id: c1.clone(),
        })
        .await;
    assert_eq!(error_code(&refused_connect), "rejected");

    // 800 mCU in 620 s is 4,646 mCU/h. With the 15 % margin it is 5,343 mCU/h.
    harness.clock.advance(620);
    harness.sim.set_usage(741.7, 2.5, 1);
    orchestrator.step().await;
    assert_eq!(l4_rate(harness), (true, Some(MilliCu(5_343))));
    assert_eq!(evidence(harness, "G11"), "PASS CALIBRATION_EXECUTOR");
    assert!(harness.snapshot().accounts[0].g11_passed);
    assert_eq!(harness.state(&c1), Some(LeaseState::StopRequested));
    harness.stop_worker().step().await;
    assert_eq!(harness.state(&c1), Some(LeaseState::Settling));
    assert_eq!(evidence(harness, "G1"), "PASS CALIBRATION_EXECUTOR");
    assert!(harness.snapshot().accounts[0].g1_passed);
    let gates = harness.snapshot().gates;
    for id in ["G1", "G4", "G11"] {
        let gate = gates.iter().find(|g| g.gate_id == id).unwrap();
        assert_eq!(gate.status, GateStatus::Pass, "{id}: {gate:?}");
    }
    harness.clock.advance(1_200);
    harness.sim.set_usage(741.5, 0.0, 0);
    assert_eq!(harness.settle().await, std::slice::from_ref(&c1));
    assert_eq!(world.settlement(&c1).settled_mcu, MilliCu(1_000));

    // Production: Touch ID approval, then a launch that repeats its values.
    let approval = world
        .approval(world.runtime_approval(SleepPolicy::StopOnSleep))
        .await;
    let lease = admitted(
        world
            .request(World::launch(SleepPolicy::StopOnSleep, &approval))
            .await,
    );
    let view = harness.lease(&lease).unwrap();
    assert_eq!(view.rate_max_mcu_h, MilliCu(5_343));
    // 5,343 mCU/h over 3,600 s of TTL and the 5,400 s tail before G1 to G3 pass.
    assert_eq!(view.reserved_mcu, MilliCu(13_358));
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    assert_eq!(evidence(harness, "G4"), "PASS DAEMON_INTERNAL");
    assert_eq!(world.status_page().active_lease_count, 1);

    // The loopback proxy relays HTTP and WebSocket. The provider token stays in the daemon.
    harness
        .sim
        .set_kernel_script(KernelScript::Report("relayed".into()));
    let connected = world
        .request(PublicIpcRequest::ConnectRuntime {
            lease_id: lease.clone(),
        })
        .await;
    let PublicIpcPayload::ConnectionReady(connection) = connected.payload.clone() else {
        panic!("no connection: {:?}", connected.payload);
    };
    assert!(connection.loopback_url.starts_with("http://127.0.0.1:"));
    let kernel = create_kernel(&connection).await;
    let mut socket = open_socket(&connection, &kernel).await;
    assert_eq!(execute(&mut socket, "print('journey')").await, "relayed\n");
    assert_eq!(
        harness.sim.executed_code().last().map(String::as_str),
        Some("print('journey')")
    );
    let upstream = harness.sim.requests_for(Route::CreateKernel).pop().unwrap();
    assert_eq!(
        upstream.header("x-colab-runtime-proxy-token"),
        Some(PROXY_TOKEN)
    );

    let mut seen = vec![
        serde_json::to_string(&connected).unwrap(),
        serde_json::to_string(&harness.snapshot()).unwrap(),
    ];
    for origin in [&surfaces.live, &surfaces.pwa] {
        let response = http()
            .get(format!("{origin}/api/snapshot"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        seen.push(response.text().await.unwrap());
    }
    let (status, body) = mcp_call(&surfaces, "ultra_lease_status", json!({})).await;
    assert_eq!(status, 200);
    seen.push(body.to_string());
    for text in &seen {
        assert!(!text.contains(PROXY_TOKEN), "{text}");
        assert!(!text.contains(harness.sim.origin()), "{text}");
    }
    // No loopback surface names the local proxy address.
    for text in &seen[2..] {
        assert!(!text.contains(&connection.local_session_id), "{text}");
    }
    let ledger = ledger_bytes(&harness.db);
    assert!(
        !ledger
            .windows(PROXY_TOKEN.len())
            .any(|part| part == PROXY_TOKEN.as_bytes())
    );

    // Tier 1: an emergency stop needs no Touch ID and no code signature.
    harness.clock.advance(700);
    harness.sim.set_usage(741.2, 5.343, 1);
    world.socket.sign_as(Signature::Unsigned);
    let deletes = harness.sim.requests_for(Route::DeleteRuntime).len();
    let stopped = world.stop(&lease).await;
    world.socket.sign_as(Signature::Menubar);
    assert!(matches!(
        stopped.payload,
        PublicIpcPayload::StopAccepted {
            outcome: KillOutcome::StopRequested,
            ..
        }
    ));
    // The proxy goes before any provider call of the stop.
    assert_eq!(
        harness.sim.requests_for(Route::DeleteRuntime).len(),
        deletes
    );
    let frame = timeout(LIMIT, socket.recv()).await.unwrap();
    assert_eq!(frame, Ok(Some(ProxyWsMessage::Close)));
    assert_shut(&connection).await;
    assert_eq!(
        harness.stages(&lease),
        [StopStage::StopRequested, StopStage::StopRecorded]
    );

    harness.clock.advance(2);
    harness.stop_worker().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    let timeline = harness.timeline(&lease);
    assert!(!timeline.provider_acceptance_not_observed);
    assert_eq!(timeline.cooldown_remaining_s, Some(1_200));

    harness.clock.advance(1_199);
    harness.sim.set_usage(741.2, 0.0, 0);
    assert!(harness.settle().await.is_empty(), "1 s before the cooldown");
    harness.clock.advance(1);
    assert_eq!(harness.settle().await, std::slice::from_ref(&lease));
    let events = harness.timeline(&lease).events;
    assert_eq!(
        events.iter().map(|e| e.stage).collect::<Vec<_>>(),
        StopStage::ALL
    );
    assert!(events.windows(2).all(|e| e[0].wall_s <= e[1].wall_s));

    // 741.5 to 741.2 CU is 300 mCU, below the estimate of 5,343 x 702 / 3,600 = 1,042 mCU.
    let settlement = world.settlement(&lease);
    assert_eq!(settlement.estimated_mcu, MilliCu(1_042));
    assert_eq!(settlement.observed_delta_mcu, Some(MilliCu(300)));
    assert_eq!(settlement.settled_mcu, MilliCu(300));
    assert_eq!(settlement.unresolved_mcu, MilliCu::ZERO);
    let usage = harness.snapshot().owner_monthly_usage;
    assert_eq!(usage.len(), 13);
    for owner in &usage {
        assert_eq!(owner.month, "2026-12", "the UTC month of the release");
        let settled = if owner.owner_id == OWNER { 1_300 } else { 0 };
        assert_eq!(
            owner.colab_settled_mcu,
            MilliCu(settled),
            "{}",
            owner.owner_id
        );
        assert_eq!(owner.colab_reserved_mcu, MilliCu::ZERO);
        assert_eq!(owner.colab_unresolved_mcu, MilliCu::ZERO);
        assert_eq!(
            owner.colab_remaining_mcu.0,
            owner.colab_limit_mcu.0 - settled,
            "{}",
            owner.owner_id
        );
    }
    assert_eq!(world.status_page().active_lease_count, 0);
}

// ---------------------------------------------------------------------------
// Journey F: two accounts, one GPU and one rate ceiling
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journey_f_a_second_profile_on_one_google_account_is_a_duplicate() {
    let mut world = World::start().await;
    world.enroll_lsc(PER_SUBJECT).await;

    let snapshot = world.harness.snapshot();
    let account = |id: &str| {
        snapshot
            .accounts
            .iter()
            .find(|a| a.profile.profile_id == id)
            .unwrap()
    };
    assert_eq!(account(PROFILE).duplicate_of_profile_id, None);
    assert_eq!(
        account(LSC).duplicate_of_profile_id.as_deref(),
        Some(PROFILE)
    );
    assert_eq!(
        account(LSC).profile.verified_subject_id,
        account(PROFILE).profile.verified_subject_id
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journey_f_the_gpu_and_the_rate_ceiling_count_all_accounts() {
    let mut world = World::calibrated().await;
    world.enroll_lsc(LSC_SUBJECT).await;
    let subjects: Vec<_> = world
        .harness
        .snapshot()
        .accounts
        .iter()
        .map(|a| {
            assert_eq!(a.duplicate_of_profile_id, None);
            a.profile.verified_subject_id.clone().unwrap()
        })
        .collect();
    assert_ne!(subjects[0], subjects[1]);

    // Each account has its own check, so each has its own freshness.
    let recorded = |world: &World| -> Vec<bool> {
        world
            .harness
            .snapshot()
            .accounts
            .iter()
            .map(|a| a.colab_balance_recorded)
            .collect()
    };
    assert_eq!(recorded(&world), [true, true]);
    world.harness.clock.advance(1_000);
    observe_profile(&world.harness.daemon, PROFILE)
        .await
        .unwrap();
    assert_eq!(recorded(&world), [true, false], "only per was read again");
    observe_profile(&world.harness.daemon, LSC).await.unwrap();
    assert_eq!(recorded(&world), [true, true]);

    // One GPU lease on `per` takes the one GPU of both accounts (decision D6).
    let lease = world.active_lease(SleepPolicy::StopOnSleep).await;
    let approval = world.approve_c1(LSC).await;
    let response = world.start_c1(LSC, &approval).await;
    let PublicIpcPayload::RuntimeRejected { decision } = &response.payload else {
        panic!("admitted: {:?}", response.payload);
    };
    println!(
        "D6 refusal: {}",
        serde_json::to_string(&response.payload).unwrap()
    );
    let reasons = serde_json::to_value(&decision.reasons).unwrap().to_string();
    assert!(reasons.contains("LaneOccupied"), "{reasons}");
    assert!(reasons.contains(&lease), "{reasons}");
    assert!(reasons.contains("CombinedRateExceeded"), "{reasons}");
    assert!(reasons.contains("\"cap_mcu_h\":18000"), "{reasons}");
    assert_eq!(world.harness.snapshot().runtime_leases.len(), 1);
    // The refusal consumed nothing.
    let pending = world.harness.snapshot().pending_approvals;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].profile_id, LSC);

    // The same ceiling holds for a second launch of the account that holds the GPU.
    let approval = world
        .approval(world.runtime_approval(SleepPolicy::KeepRunning))
        .await;
    let response = world
        .request(World::launch(SleepPolicy::KeepRunning, &approval))
        .await;
    let PublicIpcPayload::RuntimeRejected { decision } = &response.payload else {
        panic!("admitted: {:?}", response.payload);
    };
    println!(
        "D6 launch refusal: {}",
        serde_json::to_string(&response.payload).unwrap()
    );
    let reasons = serde_json::to_value(&decision.reasons).unwrap().to_string();
    assert!(reasons.contains("LaneOccupied"), "{reasons}");
    assert_eq!(world.harness.snapshot().runtime_leases.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journey_f_each_account_settles_against_its_own_balance() {
    let mut world = World::calibrated().await;
    world.enroll_lsc(LSC_SUBJECT).await;
    let harness_balance = |world: &World, cu: f64| world.harness.sim.set_usage(cu, 0.0, 0);

    harness_balance(&world, 742.5);
    let per = world.active_lease(SleepPolicy::StopOnSleep).await;
    world.harness.clock.advance(700);
    assert!(world.stop(&per).await.ok);
    world.finish_stop(&per, 742.2).await;

    // The simulator holds one balance, so set the balance of `lsc` before each of its reads.
    harness_balance(&world, 318.6);
    let approval = world.approve_c1(LSC).await;
    let lsc = admitted(world.start_c1(LSC, &approval).await);
    world.harness.orchestrator().step().await;
    assert_eq!(world.harness.state(&lsc), Some(LeaseState::Active));
    world.harness.clock.advance(300);
    assert!(world.stop(&lsc).await.ok);
    world.finish_stop(&lsc, 317.6).await;

    let (first, second) = (world.settlement(&per), world.settlement(&lsc));
    assert_eq!(first.profile_id, PROFILE);
    assert_eq!(first.observed_delta_mcu, Some(MilliCu(300)));
    assert_eq!(second.profile_id, LSC);
    assert_eq!(second.observed_delta_mcu, Some(MilliCu(1_000)));
    let usage = world.harness.snapshot().owner_monthly_usage;
    let owner = usage.iter().find(|u| u.owner_id == OWNER).unwrap();
    assert_eq!(
        owner.colab_settled_mcu.0,
        first.settled_mcu.0 + second.settled_mcu.0
    );
}

/// Two released leases on two accounts whose times overlap. The rows go in directly, because one
/// GPU serves both accounts and the simulator offers no eligible TPU.
fn seed_two_accounts(writer: &mut LedgerWriter) {
    let subject = |writer: &LedgerWriter, profile: &str| {
        writer
            .list_accounts()
            .unwrap()
            .into_iter()
            .find(|a| a.profile_id == profile)
            .and_then(|a| a.verified_subject_id)
            .unwrap()
    };
    let per = subject(writer, PROFILE);
    let lsc = subject(writer, LSC);
    // The first reading of each account is the balance that the harness read for it, so that no
    // window shows a deposit.
    for (id, profile, who, lane, accelerator, hardware, before, after) in [
        ("per-gpu", PROFILE, &per, "GPU", "L4", L4, 742_500, 742_200),
        (
            "lsc-tpu",
            LSC,
            &lsc,
            "TPU",
            "TPU v5e-1",
            "VARIANT_TPU/V5E1/SHAPE_STANDARD",
            742_500,
            742_100,
        ),
    ] {
        writer
            .raw_connection()
            .execute(
                &format!(
                    "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator,
                        state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s,
                        release_confirmed_wall_s, job_label, profile_id, verified_subject_id,
                        hardware_key, deadline_wall_s)
                     VALUES ('{id}', '{id}', '{OWNER}', '{lane}', '{accelerator}', 'SETTLING',
                        2977, 3600, 960, 7000, {}, {}, 'journey', '{profile}', '{who}',
                        '{hardware}', {})",
                    T0 - 2_000,
                    T0 - 1_300,
                    T0 + 3_600
                ),
                [],
            )
            .unwrap();
        for (wall_s, balance) in [(T0 - 2_100, before), (T0, after)] {
            writer
                .record_colab_check_for_profile(
                    profile,
                    &ColabCheck {
                        checked_wall_s: wall_s,
                        auth: ColabAuth::Oauth,
                        account_id: Some(who.clone()),
                        stage: ColabStage::Usage,
                        issue: None,
                        reading: Some(ultra_contract::AccountReading {
                            observed_wall_s: wall_s,
                            balance_mcu: MilliCu(balance),
                            rate_mcu_h: MilliCu::ZERO,
                            active_assignments: 0,
                        }),
                        inventory: ColabInventory::default(),
                    },
                )
                .unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journey_f_overlapping_windows_of_two_accounts_stay_apart() {
    let mut world = World::start().await;
    world.enroll_lsc(LSC_SUBJECT).await;
    world.harness.with_ledger(seed_two_accounts).await;

    let mut released = world.harness.settle().await;
    released.sort();
    assert_eq!(released, ["lsc-tpu", "per-gpu"]);
    assert_eq!(
        world.settlement("per-gpu").observed_delta_mcu,
        Some(MilliCu(300))
    );
    assert_eq!(
        world.settlement("lsc-tpu").observed_delta_mcu,
        Some(MilliCu(400))
    );
}

// ---------------------------------------------------------------------------
// Journey H: Mac sleep, restart, recovery and the socket
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Backend {
    calls: Mutex<Vec<&'static str>>,
}

impl Backend {
    fn record(&self, call: &'static str) {
        self.calls.lock().unwrap().push(call);
    }

    fn take(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

impl PowerBackend for Backend {
    fn acquire_assertion(&self) -> Result<u32, i32> {
        self.record("acquire");
        Ok(1)
    }
    fn release_assertion(&self, _assertion: u32) -> Result<(), i32> {
        self.record("release");
        Ok(())
    }
    fn allow_power_change(&self, _msg_id: usize) -> Result<(), i32> {
        self.record("allow");
        Ok(())
    }
    fn cancel_power_change(&self, _msg_id: usize) -> Result<(), i32> {
        self.record("cancel");
        Ok(())
    }
    fn take_events(&self) -> Option<mpsc::Receiver<PowerEvent>> {
        None
    }
}

/// The handler of `ultra-daemon`, which the binary does not export.
struct Sleeper {
    daemon: DaemonHandle,
    runtime: tokio::runtime::Handle,
}

impl PowerActionHandler for Sleeper {
    fn active_leases(&self) -> Vec<(String, SleepPolicy)> {
        self.daemon
            .latest_snapshot_arc()
            .runtime_leases
            .iter()
            .filter(|l| l.release_confirmed_wall_s.is_none())
            .map(|l| (l.lease_id.clone(), l.sleep_policy))
            .collect()
    }

    fn stop_leases(&self, lease_ids: &[String]) {
        self.runtime
            .block_on(self.daemon.request_power_sleep_stop(lease_ids.to_vec()))
            .unwrap();
    }

    fn reconcile_on_wake(&self) {
        self.daemon.orchestrator_notifier().notify_one();
    }
}

fn monitor(world: &World) -> (Arc<Backend>, PowerMonitor<Backend, Sleeper>) {
    let backend = Arc::new(Backend::default());
    let handler = Arc::new(Sleeper {
        daemon: world.harness.daemon.clone(),
        runtime: tokio::runtime::Handle::current(),
    });
    (backend.clone(), PowerMonitor::new(backend, handler))
}

/// The monitor blocks its thread until the stop is recorded, as the system callback does.
fn power_event(monitor: &PowerMonitor<Backend, Sleeper>, event: PowerEvent) {
    tokio::task::block_in_place(|| monitor.handle_event(event));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journey_h_a_sleep_stops_only_a_lease_that_stops_on_sleep() {
    let world = World::calibrated().await;
    let harness = &world.harness;

    // KEEP_RUNNING: the Mac may not idle-sleep, and a forced sleep sends no stop.
    let kept = world.active_lease(SleepPolicy::KeepRunning).await;
    let (backend, mut power) = monitor(&world);
    power.sync_active_leases(1).unwrap();
    power_event(&power, PowerEvent::CanSystemSleep { msg_id: 1 });
    power_event(&power, PowerEvent::SystemWillSleep { msg_id: 2 });
    assert_eq!(backend.take(), ["acquire", "cancel", "allow"]);
    assert_eq!(harness.state(&kept), Some(LeaseState::Active));
    assert!(harness.sim.requests_for(Route::DeleteRuntime).is_empty());

    // After the wake the daemon reads the runtime again, and it stays.
    harness.clock.sleep(300);
    harness.reaper().step(&harness.daemon).await.unwrap();
    assert_eq!(harness.state(&kept), Some(LeaseState::Unknown));
    power_event(&power, PowerEvent::SystemHasPoweredOn);
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&kept), Some(LeaseState::Active));
    assert!(harness.snapshot().reconciliation_pending);
    let cleared = world
        .approved(PublicIpcRequest::ClearReconciliation {
            note: "the runtime is in the Colab list".into(),
        })
        .await;
    assert!(cleared.ok, "{:?}", cleared.payload);
    assert!(!harness.snapshot().reconciliation_pending);
    harness.clock.advance(60);
    assert!(world.stop(&kept).await.ok);
    world.finish_stop(&kept, 742.0).await;
    power.sync_active_leases(0).unwrap();
    assert_eq!(backend.take(), ["release"]);

    // STOP_ON_SLEEP: the stop is in the ledger before the daemon lets the Mac sleep.
    let stopped = world.active_lease(SleepPolicy::StopOnSleep).await;
    power_event(&power, PowerEvent::SystemWillSleep { msg_id: 3 });
    assert_eq!(backend.take(), ["allow"]);
    assert_eq!(harness.state(&stopped), Some(LeaseState::StopRequested));
    world.finish_stop(&stopped, 741.0).await;
    assert_eq!(
        harness
            .timeline(&stopped)
            .events
            .iter()
            .map(|e| e.stage)
            .collect::<Vec<_>>(),
        StopStage::ALL
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journey_h_a_restart_gives_a_new_instance_and_keeps_the_stop() {
    let mut world = World::calibrated().await;
    let lease = world.active_lease(SleepPolicy::StopOnSleep).await;
    assert!(world.stop(&lease).await.ok);
    let before = world.status_page();
    assert_eq!(
        before.daemon_instance_id,
        world.harness.daemon.daemon_instance_id()
    );

    world.restart().await;
    let after = world.status_page();
    assert_ne!(after.daemon_instance_id, 0);
    assert_ne!(after.daemon_instance_id, before.daemon_instance_id);
    assert_eq!(
        after.daemon_instance_id,
        world.harness.daemon.daemon_instance_id()
    );
    let pong = world.request(PublicIpcRequest::Ping).await;
    let PublicIpcPayload::Pong {
        daemon_instance_id, ..
    } = pong.payload
    else {
        panic!("not a pong: {:?}", pong.payload);
    };
    assert_eq!(daemon_instance_id, after.daemon_instance_id);

    // The new daemon finds the stop in its ledger. No caller sends it again.
    assert_eq!(world.harness.state(&lease), Some(LeaseState::StopRequested));
    world.finish_stop(&lease, 742.0).await;
    assert!(world.harness.sim.runtime_names().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journey_h_an_operator_recovers_an_unclear_create_and_its_hold() {
    let world = World::calibrated().await;
    let harness = &world.harness;
    let approval = world
        .approval(world.runtime_approval(SleepPolicy::StopOnSleep))
        .await;
    let lease = admitted(
        world
            .request(World::launch(SleepPolicy::StopOnSleep, &approval))
            .await,
    );
    // The create gets no answer and makes no runtime.
    harness
        .sim
        .inject_once(Route::CreateRuntime, Fault::Disconnect);
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Starting));

    let confirm = || PublicIpcRequest::ConfirmAmbiguousAbsent {
        lease_id: lease.clone(),
        note: "no runtime in the Colab list".into(),
    };
    harness.clock.advance(121);
    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    assert!(!world.approved(confirm()).await.ok, "quiet time not over");
    harness.clock.advance(60);
    orchestrator.step().await;
    let response = world.approved(confirm()).await;
    assert!(response.ok, "{:?}", response.payload);
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));

    // The balance does not move, so the estimate stays held until a person closes it.
    harness.clock.advance(1_200);
    assert_eq!(harness.settle().await, std::slice::from_ref(&lease));
    let held = world.settlement(&lease);
    assert_eq!(held.resolved_wall_s, None);
    assert!(held.unresolved_mcu > MilliCu::ZERO);
    let response = world
        .approved(PublicIpcRequest::ClearUnresolvedHold {
            settlement_id: held.settlement_id,
            note: "no charge in Colab".into(),
        })
        .await;
    assert!(response.ok, "{:?}", response.payload);
    let closed = world.settlement(&lease);
    assert!(closed.resolved_wall_s.is_some());
    assert_eq!(closed.unresolved_mcu, MilliCu::ZERO);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journey_h_the_menu_bar_app_changes_an_account_over_ipc_v4() {
    let world = World::start().await;
    let account = |world: &World| {
        world
            .harness
            .snapshot()
            .accounts
            .into_iter()
            .find(|a| a.profile.profile_id == LSC)
            .unwrap()
            .profile
    };
    let before = account(&world);
    let upsert = PublicIpcRequest::UpsertAccount(AccountUpsertRequest {
        profile_id: LSC.into(),
        alias: "LSC work".into(),
        short_code: "LSC".into(),
        colab_auth: ColabAuth::Adc,
        keychain_service: "ultra-cockpit.colab".into(),
        keychain_account: LSC.into(),
        gcp_project_id: Some("synthetic-project-lsc".into()),
        bq_billing_table: None,
        gcloud_config: Some(LSC.into()),
        adc_credentials_path: None,
        enabled: true,
    });

    // No proof, and then a signed CLI with a proof: neither changes the account.
    assert!(!world.request(upsert.clone()).await.ok);
    world.socket.sign_as(Signature::Cli);
    assert!(!world.approved(upsert.clone()).await.ok);
    assert_eq!(account(&world), before);

    world.socket.sign_as(Signature::Menubar);
    let response = world.approved(upsert).await;
    assert!(response.ok, "{:?}", response.payload);
    let after = account(&world);
    assert_eq!(after.alias, "LSC work");
    assert_eq!(after.short_code, "LSC");
    assert_eq!(after.colab_auth, ColabAuth::Adc);
    assert_eq!(
        after.gcp_project_id.as_deref(),
        Some("synthetic-project-lsc")
    );
    assert_eq!(after.gcloud_config.as_deref(), Some(LSC));
    assert_eq!(after.bq_billing_table, None);
    assert_eq!(after.adc_credentials_path, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journey_h_the_socket_refuses_each_v3_write() {
    let world = World::calibrated().await;
    let lease = world.active_lease(SleepPolicy::StopOnSleep).await;
    let v3 = |request: IpcRequest| IpcEnvelope {
        protocol_version: PROTOCOL_VERSION,
        idempotency_key: Uuid::new_v4().to_string(),
        caller: "journey".into(),
        request,
    };
    let before = world.harness.snapshot().runtime_leases;

    // Each request of the v3 contract that is not a read. The refusal table of the daemon is an
    // exhaustive match, so a new request cannot reach the engine by default.
    let writes = [
        IpcRequest::RequestLease {
            account_id: None,
            owner_id: OWNER.into(),
            accelerator: Accelerator::L4Ada,
            ttl_s: Seconds(600),
            tail_s: None,
            job_label: "v3".into(),
            replacing_lease_id: None,
        },
        IpcRequest::RequestStop {
            lease_id: Some(lease.clone()),
            reason: "v3".into(),
        },
        IpcRequest::StopTargets {
            lease_ids: vec![lease.clone()],
            reason: "v3".into(),
        },
        IpcRequest::ConfirmRelease {
            lease_id: lease.clone(),
            confirmed_wall_s: T0,
        },
        IpcRequest::FinalizeSettlement {
            lease_id: lease.clone(),
        },
        IpcRequest::ClearReconciliation { note: "v3".into() },
        IpcRequest::RecordBalanceRefresh {
            account_id: None,
            balance_mcu: MilliCu(1),
            observed_wall_s: T0,
            oldest_tranche_age_days: 1,
        },
        IpcRequest::RecordGate {
            gate_id: "G2".into(),
            status: GateStatus::Pass,
            evidence_summary: "v3".into(),
            detail: "v3".into(),
        },
        IpcRequest::RunLocalProbes,
        IpcRequest::TriggerReconcile,
        IpcRequest::SyncTelemetry,
        IpcRequest::SyncTelemetryWait,
        IpcRequest::RecordFlowUsage {
            owner_id: OWNER.into(),
            video_delta: 1,
            music_delta: 1,
            note: "v3".into(),
        },
        IpcRequest::RecordGcpSpend {
            account_id: None,
            owner_id: OWNER.into(),
            project_id: "v3".into(),
            route: "v3".into(),
            cost_uusd: MicroUsd(1),
        },
        IpcRequest::RefreshColab,
        IpcRequest::RefreshColabAccount {
            profile_id: PROFILE.into(),
        },
        IpcRequest::UpsertAccount {
            profile_id: LSC.into(),
            alias: "changed by v3".into(),
            short_code: "V3".into(),
            colab_auth: ColabAuth::Oauth,
            keychain_service: "v3".into(),
            keychain_account: "v3".into(),
            gcp_project_id: None,
            bq_billing_table: None,
            gcloud_config: None,
            adc_credentials_path: None,
            enabled: false,
        },
        IpcRequest::SetActiveAgyAccount {
            profile_id: LSC.into(),
        },
    ];
    assert_eq!(writes.len(), 18);
    let accounts = world.harness.snapshot().accounts[1].profile.clone();

    for request in writes {
        let response: IpcResponse = world.socket.call(&v3(request.clone())).await;
        assert!(!response.ok, "{request:?}");
        let IpcPayload::Error { code, .. } = response.payload else {
            panic!("{request:?}: {:?}", response.payload);
        };
        assert_eq!(code, "v3_write_disabled", "{request:?}");
    }
    assert_eq!(world.harness.snapshot().runtime_leases, before);
    assert_eq!(world.harness.snapshot().accounts[1].profile, accounts);
    assert_ne!(gate(&world.harness, "G2"), Some(GateStatus::Pass));

    // A v3 read still works.
    let response: IpcResponse = world.socket.call(&v3(IpcRequest::GetSnapshot)).await;
    assert!(response.ok);
}

// ---------------------------------------------------------------------------
// Journey I: faults and hostile local callers
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journey_i_a_confirmed_capacity_refusal_keeps_the_c1_approval() {
    let world = World::start().await;
    let harness = &world.harness;
    let approval = world.approve_c1(PROFILE).await;
    harness.sim.inject_once(
        Route::CreateRuntime,
        Fault::Refuse {
            status: 400,
            rpc_status: "RESOURCE_EXHAUSTED",
        },
    );
    let lease = admitted(world.start_c1(PROFILE, &approval).await);
    harness.orchestrator().step().await;

    assert_eq!(harness.state(&lease), None);
    let state = ledger_text(
        &harness.db,
        &format!("SELECT state FROM leases WHERE lease_id = '{lease}'"),
    );
    assert_eq!(state, "VOIDED");
    let pending = harness.snapshot().pending_approvals;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].kind, ApprovalKind::Calibration);
    assert_eq!(pending[0].consumed_by_lease_id, None);
    assert!(harness.snapshot().settlements.is_empty());
    assert!(harness.sim.executed_code().is_empty());

    // The same approval serves the next try.
    let lease = admitted(world.start_c1(PROFILE, &approval).await);
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    assert!(harness.snapshot().pending_approvals.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journey_i_a_404_delete_is_never_shown_as_accepted() {
    let world = World::calibrated().await;
    let harness = &world.harness;
    let lease = world.active_lease(SleepPolicy::StopOnSleep).await;

    // Something else removes the runtime, and the list read fails once.
    let provider = harness.provider();
    let account = harness.snapshot().accounts[0].profile.clone();
    let session = provider.session(&account, None).await.unwrap();
    let other: ColabTerminator = provider.new_terminator().unwrap();
    let name = harness.sim.runtime_names().remove(0);
    other.delete_runtime(&session, &name).await.unwrap();
    harness
        .sim
        .inject_once(Route::ListRuntimes, Fault::Unavailable);

    assert!(world.stop(&lease).await.ok);
    let mut worker = harness.stop_worker();
    worker.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    assert!(harness.timeline(&lease).provider_acceptance_not_observed);
    assert!(
        !harness
            .stages(&lease)
            .contains(&StopStage::RemovalConfirmed)
    );

    harness.clock.advance(1);
    worker.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    let stages = harness.stages(&lease);
    assert!(stages.contains(&StopStage::RemovalConfirmed));
    assert!(!stages.contains(&StopStage::ProviderAccepted));
    assert!(harness.timeline(&lease).provider_acceptance_not_observed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journey_i_a_blind_account_stops_its_runtime_after_900_s() {
    let world = World::calibrated().await;
    let harness = &world.harness;
    let lease = world.active_lease(SleepPolicy::KeepRunning).await;
    harness.sim.inject(Route::CcuInfo, Fault::Unavailable);
    let mut reaper = harness.reaper();
    reaper.step(&harness.daemon).await.unwrap();

    harness.clock.advance(899);
    reaper.step(&harness.daemon).await.unwrap();
    assert!(harness.alert().contains("No verified account reading"));
    assert_eq!(harness.state(&lease), Some(LeaseState::Active), "899 s");
    harness.clock.advance(1);
    reaper.step(&harness.daemon).await.unwrap();
    // The stop needs no person, also for a lease that keeps running on sleep.
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    harness.stop_worker().step().await;
    assert!(harness.sim.runtime_names().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journey_i_hostile_local_callers_change_nothing_but_can_stop() {
    let world = World::calibrated().await;
    let harness = &world.harness;
    let lease = world.active_lease(SleepPolicy::StopOnSleep).await;
    let connection = world.connect(&lease).await;
    let surfaces = surfaces(&harness.daemon).await;

    // :4011 refuses each tool that changes state, and :4012 has no remote kill.
    for (tool, arguments) in [
        (
            "ultra_lease_request",
            json!({"idempotency_key": "12345678", "owner_id": OWNER,
                   "accelerator": "L4", "ttl_s": 600, "job_label": "x"}),
        ),
        (
            "ultra_lease_stop",
            json!({"idempotency_key": "12345678", "lease_id": lease, "reason": "x"}),
        ),
        ("ultra_manifest_dispatch", json!({"lease_id": lease})),
    ] {
        let (status, _) = mcp_call(&surfaces, tool, arguments).await;
        assert_eq!(status, 403, "{tool}");
    }
    let kill = http()
        .post(format!("{}/api/kill", surfaces.pwa))
        .header("x-ultra-operator-token", "operator-token")
        .header("x-ultra-kill", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(kill.status(), 501);

    // The proxy refuses a web page of another origin and the TRACE method.
    let kernels = format!("{}/api/kernels", connection.loopback_url);
    let upstream = harness.sim.requests().len();
    let foreign = http()
        .post(&kernels)
        .header("origin", "https://example.invalid")
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), 403);
    let trace = http()
        .request(reqwest::Method::TRACE, &kernels)
        .send()
        .await
        .unwrap();
    assert_eq!(trace.status(), 405);
    assert_eq!(harness.sim.requests().len(), upstream);

    // An unsigned program gets no Tier-2 (Touch ID) and no Tier-3 (signed client) request.
    world.socket.sign_as(Signature::Unsigned);
    let tier_2 = world
        .approved(world.runtime_approval(SleepPolicy::StopOnSleep))
        .await;
    assert_eq!(error_code(&tier_2), "peer_not_trusted");
    let tier_2 = world
        .approved(PublicIpcRequest::ClearReconciliation { note: "x".into() })
        .await;
    assert_eq!(error_code(&tier_2), "peer_not_trusted");
    for request in [
        World::launch(SleepPolicy::StopOnSleep, "appr-none"),
        PublicIpcRequest::ConnectRuntime {
            lease_id: lease.clone(),
        },
    ] {
        assert_eq!(
            error_code(&world.request(request).await),
            "peer_not_trusted"
        );
    }
    // The signed CLI cannot take the place of the menu bar app for Touch ID.
    world.socket.sign_as(Signature::Cli);
    let by_cli = world
        .approved(world.runtime_approval(SleepPolicy::StopOnSleep))
        .await;
    assert_eq!(error_code(&by_cli), "menubar_required");
    assert!(harness.snapshot().pending_approvals.is_empty());
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));

    // Tier 1 still works for the unsigned program.
    world.socket.sign_as(Signature::Unsigned);
    let stopped = world.stop(&lease).await;
    assert!(stopped.ok, "{:?}", stopped.payload);
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    assert_shut(&connection).await;
}
