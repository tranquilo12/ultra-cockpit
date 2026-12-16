//! Offline tests of the IPC v4 trust tiers on a real Unix-domain socket.
//!
//! A simulation ledger takes a mock verifier, so the tier rules can meet each kind of signature.
//! A separate test proves the macOS signature check itself with a program that Apple signed. No
//! test reaches a host, a Keychain item or a signing key.
#![cfg(target_os = "macos")]

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use common::{Harness, ManualClock, OWNER, PROFILE, T0};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::watch;
use ultra_contract::{
    ColabAuth, GateStatus, HumanAuthProof, IPC_MAGIC, IpcEnvelope, IpcPayload, IpcRequest,
    IpcResponse, PROTOCOL_VERSION, PROTOCOL_VERSION_V4, PublicIpcEnvelope, PublicIpcPayload,
    PublicIpcRequest, PublicIpcResponse, decode_postcard_payload, encode_postcard_frame,
};
use ultra_control::ipc::{serve_unix_ipc, serve_unix_ipc_with_verifier};
use ultra_control::peer_auth::{
    AuditToken, MacOsPeerVerifier, PeerAuthError, PeerVerifier, SignedPeer, check_requirement,
};
use ultra_control::runtime::{DaemonHandle, RuntimeServices};
use ultra_control::shutdown::{DaemonTasks, drain_and_close};
use ultra_domain::{Accelerator, AdmissionPolicy, MicroUsd, MilliCu, Seconds};
use ultra_engine::{CockpitEngine, SystemClockSource};
use ultra_provider::simulator::{Fault, Route};
use ultra_store::{LedgerKind, LedgerWriter, OpenMode};
use uuid::Uuid;

/// The codes with which the socket server refuses a request before the daemon sees it.
const REFUSAL_CODES: [&str; 9] = [
    "peer_not_trusted",
    "menubar_required",
    "human_auth_required",
    "human_auth_invalid_nonce",
    "human_auth_hash_mismatch",
    "human_auth_stale",
    "human_auth_replay",
    "human_auth_busy",
    "human_auth_unavailable",
];

#[derive(Debug, Clone, Copy)]
enum Signature {
    Menubar,
    Cli,
    OtherTeam,
    Expired,
    Unsigned,
}

struct MockVerifier {
    signature: Mutex<Signature>,
    calls: AtomicUsize,
}

impl MockVerifier {
    fn new(signature: Signature) -> Arc<Self> {
        Arc::new(Self {
            signature: Mutex::new(signature),
            calls: AtomicUsize::new(0),
        })
    }

    fn sign_as(&self, signature: Signature) {
        *self
            .signature
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = signature;
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl PeerVerifier for MockVerifier {
    fn identify(&self, _token: &AuditToken) -> Result<SignedPeer, PeerAuthError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        // The status values are those of Security.framework for each case.
        let status = match *self
            .signature
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
        {
            Signature::Menubar => return Ok(SignedPeer::Menubar),
            Signature::Cli => return Ok(SignedPeer::Cli),
            Signature::OtherTeam => -67_050,
            Signature::Expired => -2_147_409_654,
            Signature::Unsigned => -67_062,
        };
        Err(PeerAuthError::Rejected { status })
    }
}

/// `sun_path` holds 104 bytes, and the Cargo target folder of a worktree can be longer.
fn scratch() -> PathBuf {
    let name = Uuid::new_v4().simple().to_string();
    let dir = std::env::temp_dir().join(format!("uc4-{}", &name[..8]));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn daemon(dir: &Path, kind: LedgerKind, clock: &Arc<ManualClock>) -> DaemonHandle {
    let writer = LedgerWriter::open_file_with_kind(
        &dir.join("cockpit.db"),
        OpenMode::CreateOrOpen,
        kind,
        T0,
    )
    .unwrap();
    DaemonHandle::spawn_runtime(
        CockpitEngine::new(writer, AdmissionPolicy::default()),
        RuntimeServices {
            clock: clock.clone(),
            provider: None,
        },
        None,
    )
    .unwrap()
}

struct Server {
    daemon: DaemonHandle,
    clock: Arc<ManualClock>,
    socket: PathBuf,
    stop: watch::Sender<bool>,
    dir: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Server {
    /// A simulation daemon with a mock verifier, or with `None` a production daemon with the
    /// verifier that `ultra-daemon` uses.
    async fn start(verifier: Option<Arc<MockVerifier>>) -> Self {
        Self::start_in(scratch(), "d.sock", ManualClock::new(), verifier).await
    }

    /// End this daemon and start a new one on the same ledger.
    async fn restart(mut self, verifier: Arc<MockVerifier>) -> Self {
        let _ = self.stop.send(true);
        self.daemon.shutdown().await;
        // The new server keeps the folder, so the drop of the old one must not remove it.
        let dir = std::mem::take(&mut self.dir);
        Self::start_in(dir, "e.sock", self.clock.clone(), Some(verifier)).await
    }

    async fn start_in(
        dir: PathBuf,
        socket_name: &str,
        clock: Arc<ManualClock>,
        verifier: Option<Arc<MockVerifier>>,
    ) -> Self {
        let socket = dir.join(socket_name);
        let kind = if verifier.is_some() {
            LedgerKind::Simulation
        } else {
            LedgerKind::Production
        };
        let daemon = daemon(&dir, kind, &clock);
        let (stop, shutdown) = watch::channel(false);
        let (path, handle) = (socket.clone(), daemon.clone());
        tokio::spawn(async move {
            match verifier {
                Some(mock) => serve_unix_ipc_with_verifier(&path, handle, shutdown, mock).await,
                None => serve_unix_ipc(&path, handle, shutdown).await,
            }
        });
        for _ in 0..200 {
            if UnixStream::connect(&socket).await.is_ok() {
                return Self {
                    daemon,
                    clock,
                    socket,
                    stop,
                    dir,
                };
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the server did not start");
    }

    fn proof(&self, request: &PublicIpcRequest, nonce: &str, age_s: i64) -> HumanAuthProof {
        HumanAuthProof {
            policy_nonce: nonce.into(),
            canonical_request_sha256: request.canonical_request_hash().unwrap(),
            authenticated_wall_s: self.clock.sample().wall_s - age_s,
            biometry_or_passcode: "test".into(),
        }
    }

    /// `"ok"`, or the error code of the response.
    async fn outcome(&self, request: PublicIpcRequest, proof: Option<HumanAuthProof>) -> String {
        let response: PublicIpcResponse = json_call(&self.socket, &envelope(request, proof)).await;
        assert_eq!(response.protocol_version, PROTOCOL_VERSION_V4);
        match response.payload {
            PublicIpcPayload::Error { code, .. } => code,
            other => {
                assert!(response.ok, "{other:?}");
                "ok".into()
            }
        }
    }
}

fn envelope(request: PublicIpcRequest, human_auth: Option<HumanAuthProof>) -> PublicIpcEnvelope {
    PublicIpcEnvelope {
        protocol_version: PROTOCOL_VERSION_V4,
        idempotency_key: Uuid::new_v4().to_string(),
        caller: "test".into(),
        human_auth,
        request,
    }
}

async fn read_json<T: DeserializeOwned>(stream: &mut BufReader<UnixStream>) -> T {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn read_postcard<T: DeserializeOwned>(stream: &mut BufReader<UnixStream>) -> T {
    let read = async {
        let mut header = [0u8; 6];
        stream.read_exact(&mut header).await.unwrap();
        assert_eq!(header[0..2], IPC_MAGIC);
        let length = u32::from_le_bytes([header[2], header[3], header[4], header[5]]);
        let mut payload = vec![0u8; length as usize];
        stream.read_exact(&mut payload).await.unwrap();
        payload
    };
    let payload = tokio::time::timeout(Duration::from_secs(10), read)
        .await
        .unwrap();
    decode_postcard_payload(&payload).unwrap()
}

async fn connect(socket: &Path, bytes: &[u8]) -> BufReader<UnixStream> {
    let mut stream = BufReader::new(UnixStream::connect(socket).await.unwrap());
    stream.write_all(bytes).await.unwrap();
    stream
}

fn json_line<T: Serialize>(message: &T) -> Vec<u8> {
    let mut line = serde_json::to_vec(message).unwrap();
    line.push(b'\n');
    line
}

async fn json_call<Q: Serialize, R: DeserializeOwned>(socket: &Path, request: &Q) -> R {
    read_json(&mut connect(socket, &json_line(request)).await).await
}

async fn postcard_call<Q: Serialize, R: DeserializeOwned>(socket: &Path, request: &Q) -> R {
    let frame = encode_postcard_frame(request).unwrap();
    read_postcard(&mut connect(socket, &frame).await).await
}

fn stop_selected() -> PublicIpcRequest {
    PublicIpcRequest::StopSelected {
        lease_ids: vec!["lease-unknown".into()],
        reason: "test".into(),
    }
}

/// A human-gated request that the ledger accepts without other evidence.
fn clear_reconciliation(note: &str) -> PublicIpcRequest {
    PublicIpcRequest::ClearReconciliation { note: note.into() }
}

#[tokio::test(flavor = "multi_thread")]
async fn emergency_stops_and_reads_never_consult_the_verifier() {
    let mock = MockVerifier::new(Signature::Unsigned);
    let server = Server::start(Some(mock.clone())).await;
    let requests = [
        stop_selected(),
        PublicIpcRequest::StopAllConfirmed {
            expected_lease_ids: vec!["lease-unknown".into()],
            reason: "test".into(),
        },
        PublicIpcRequest::Disconnect {
            lease_id: "lease-unknown".into(),
            connection_id: None,
        },
        PublicIpcRequest::Ping,
        PublicIpcRequest::GetSnapshot,
        PublicIpcRequest::Search {
            query: "test".into(),
            limit: 1,
        },
    ];
    for request in requests {
        let code = server.outcome(request.clone(), None).await;
        assert!(
            !REFUSAL_CODES.contains(&code.as_str()),
            "{request:?}: {code}"
        );
    }
    assert_eq!(mock.calls(), 0);
    // The ledger, not the socket server, refused the unknown lease.
    assert_eq!(server.outcome(stop_selected(), None).await, "rejected");
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_client_requests_need_an_allowlisted_signature() {
    let mock = MockVerifier::new(Signature::Menubar);
    let server = Server::start(Some(mock.clone())).await;
    for signature in [Signature::Menubar, Signature::Cli] {
        mock.sign_as(signature);
        let code = server
            .outcome(PublicIpcRequest::TriggerReconcile, None)
            .await;
        assert_eq!(code, "ok", "{signature:?}");
    }
    for signature in [
        Signature::OtherTeam,
        Signature::Expired,
        Signature::Unsigned,
    ] {
        mock.sign_as(signature);
        let code = server
            .outcome(PublicIpcRequest::TriggerReconcile, None)
            .await;
        assert_eq!(code, "peer_not_trusted", "{signature:?}");
    }
    assert_eq!(mock.calls(), 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn human_gated_requests_need_the_menu_bar_app_and_a_proof() {
    let mock = MockVerifier::new(Signature::Cli);
    let server = Server::start(Some(mock.clone())).await;
    let request = clear_reconciliation("checked");
    let proof = server.proof(&request, "nonce-1", 0);

    let cases = [
        (Signature::Cli, "menubar_required"),
        (Signature::OtherTeam, "peer_not_trusted"),
        (Signature::Expired, "peer_not_trusted"),
        (Signature::Unsigned, "peer_not_trusted"),
    ];
    for (signature, expected) in cases {
        mock.sign_as(signature);
        let code = server.outcome(request.clone(), Some(proof.clone())).await;
        assert_eq!(code, expected, "{signature:?}");
    }

    mock.sign_as(Signature::Menubar);
    assert_eq!(
        server.outcome(request.clone(), None).await,
        "human_auth_required"
    );
    // The refused attempts above did not use up the nonce.
    assert_eq!(server.outcome(request, Some(proof)).await, "ok");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_proof_is_for_one_request_one_use_and_120_seconds() {
    let server = Server::start(Some(MockVerifier::new(Signature::Menubar))).await;
    let request = clear_reconciliation("checked");
    let send = |proof: HumanAuthProof| server.outcome(request.clone(), Some(proof));

    let for_other_values = server.proof(&clear_reconciliation("other"), "nonce-a", 0);
    assert_eq!(send(for_other_values).await, "human_auth_hash_mismatch");
    for age_s in [121, -121, i64::from(u32::MAX)] {
        let proof = server.proof(&request, "nonce-a", age_s);
        assert_eq!(send(proof).await, "human_auth_stale", "{age_s}");
    }
    for nonce in [String::new(), "n".repeat(129)] {
        let proof = server.proof(&request, &nonce, 0);
        assert_eq!(send(proof).await, "human_auth_invalid_nonce");
    }

    // The limits are inclusive, and the refused attempts did not use up `nonce-a`.
    assert_eq!(send(server.proof(&request, "nonce-a", 120)).await, "ok");
    assert_eq!(send(server.proof(&request, "nonce-b", -120)).await, "ok");
    assert_eq!(
        send(server.proof(&request, "nonce-a", 0)).await,
        "human_auth_replay"
    );

    // A nonce is also used up for every other request.
    let other = clear_reconciliation("another");
    let proof = server.proof(&other, "nonce-b", 0);
    assert_eq!(
        server.outcome(other, Some(proof)).await,
        "human_auth_replay"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_used_proof_stays_used_after_a_daemon_restart() {
    let mock = MockVerifier::new(Signature::Menubar);
    let server = Server::start(Some(mock.clone())).await;
    let request = clear_reconciliation("checked");
    let proof = server.proof(&request, "nonce-restart", 0);
    let code = server.outcome(request.clone(), Some(proof.clone())).await;
    assert_eq!(code, "ok");

    // The nonce cache in memory is new, and the proof is still young enough to pass the age
    // check. Only the ledger knows the nonce.
    let server = server.restart(mock).await;
    let code = server.outcome(request.clone(), Some(proof)).await;
    assert_eq!(code, "human_auth_replay");
    let fresh = server.proof(&request, "nonce-after-restart", 0);
    assert_eq!(server.outcome(request, Some(fresh)).await, "ok");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_used_proof_stays_used_after_the_wall_clock_jumps_forward_and_back() {
    let mock = MockVerifier::new(Signature::Menubar);
    let server = Server::start(Some(mock.clone())).await;
    let request = clear_reconciliation("checked");
    let proof = server.proof(&request, "nonce-jump", 0);
    let code = server.outcome(request.clone(), Some(proof.clone())).await;
    assert_eq!(code, "ok");

    // The clock jumps a day ahead, another approval arrives, and then the clock is corrected.
    server.clock.advance(86_400);
    let later = server.proof(&request, "nonce-later", 0);
    assert_eq!(server.outcome(request.clone(), Some(later)).await, "ok");
    server.clock.set_back(86_400);

    // The proof passes the age check again, and the new daemon has an empty cache.
    let server = server.restart(mock).await;
    let code = server.outcome(request, Some(proof)).await;
    assert_eq!(code, "human_auth_replay");
}

#[tokio::test(flavor = "multi_thread")]
async fn local_probes_need_a_signed_client() {
    let mock = MockVerifier::new(Signature::Unsigned);
    let server = Server::start(Some(mock)).await;
    // Refused before the daemon sees it, so no program starts here.
    let code = server.outcome(PublicIpcRequest::RunLocalProbes, None).await;
    assert_eq!(code, "peer_not_trusted");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_production_ledger_refuses_a_custom_verifier() {
    let dir = scratch();
    let daemon = daemon(&dir, LedgerKind::Production, &ManualClock::new());
    let socket = dir.join("d.sock");
    let (_stop, shutdown) = watch::channel(false);
    let mock = MockVerifier::new(Signature::Menubar);
    let error = serve_unix_ipc_with_verifier(&socket, daemon, shutdown, mock)
        .await
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(!socket.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_production_server_refuses_this_unsigned_process() {
    let server = Server::start(None).await;
    let request = PublicIpcRequest::RefreshColab;
    assert_eq!(server.outcome(request, None).await, "peer_not_trusted");
    let request = clear_reconciliation("checked");
    let proof = server.proof(&request, "nonce-1", 0);
    assert_eq!(
        server.outcome(request, Some(proof)).await,
        "peer_not_trusted"
    );
    assert_eq!(server.outcome(stop_selected(), None).await, "rejected");
    assert_eq!(server.outcome(PublicIpcRequest::Ping, None).await, "ok");
}

#[test]
fn the_macos_verifier_checks_the_running_code_of_the_peer() {
    let dir = scratch();
    let socket = dir.join("d.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    // `nc` holds the connection while its input stays open.
    let mut nc = Command::new("/usr/bin/nc")
        .arg("-U")
        .arg(&socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let (stream, _) = listener.accept().unwrap();
    let token = AuditToken::of_peer(&stream).unwrap();

    let apple_nc = "anchor apple and identifier \"com.apple.nc\"";
    check_requirement(&token, apple_nc).unwrap();
    for requirement in [
        "anchor apple and identifier \"com.apple.ls\"",
        "anchor apple generic and certificate leaf[subject.OU] = \"G79P94VFF2\"",
    ] {
        let result = check_requirement(&token, requirement);
        assert!(
            matches!(result, Err(PeerAuthError::Rejected { .. })),
            "{requirement}: {result:?}"
        );
    }
    let result = MacOsPeerVerifier.identify(&token);
    assert!(
        matches!(result, Err(PeerAuthError::Rejected { .. })),
        "{result:?}"
    );
    // A requirement that does not parse must not become "no requirement".
    let result = check_requirement(&token, "not a requirement");
    assert!(
        matches!(result, Err(PeerAuthError::Security { .. })),
        "{result:?}"
    );

    let _ = nc.kill();
    let _ = nc.wait();
    // The token of an ended process finds no code.
    assert!(check_requirement(&token, apple_nc).is_err());

    // This test binary has an ad hoc signature, so it has no Apple anchor.
    let _client = std::os::unix::net::UnixStream::connect(&socket).unwrap();
    let (own, _) = listener.accept().unwrap();
    let token = AuditToken::of_peer(&own).unwrap();
    assert!(check_requirement(&token, "anchor apple").is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn protocol_v3_and_v4_share_the_socket() {
    let server = Server::start(Some(MockVerifier::new(Signature::Unsigned))).await;

    for version in [PROTOCOL_VERSION, 2, 5] {
        let request = IpcEnvelope {
            protocol_version: version,
            idempotency_key: "v3".into(),
            caller: "test".into(),
            request: IpcRequest::Ping,
        };
        let by_json: IpcResponse = json_call(&server.socket, &request).await;
        let by_postcard: IpcResponse = postcard_call(&server.socket, &request).await;
        for response in [by_json, by_postcard] {
            assert_eq!(response.protocol_version, PROTOCOL_VERSION);
            match response.payload {
                IpcPayload::Pong { .. } => assert_eq!(version, PROTOCOL_VERSION),
                IpcPayload::Error { code, .. } => assert_eq!(code, "protocol_mismatch"),
                other => panic!("{other:?}"),
            }
        }
    }

    let request = envelope(PublicIpcRequest::Ping, None);
    let by_json: PublicIpcResponse = json_call(&server.socket, &request).await;
    let by_postcard: PublicIpcResponse = postcard_call(&server.socket, &request).await;
    for response in [by_json, by_postcard] {
        assert!(response.ok);
        assert_eq!(response.idempotency_key, request.idempotency_key);
        assert!(matches!(
            response.payload,
            PublicIpcPayload::Pong { daemon_instance_id, protocol_version: PROTOCOL_VERSION_V4, .. }
                if daemon_instance_id == server.daemon.daemon_instance_id()
        ));
    }

    // A v4 frame that does not decode gets a v4 error.
    let mut frame = IPC_MAGIC.to_vec();
    frame.extend_from_slice(&2u32.to_le_bytes());
    frame.extend_from_slice(&[4, 0xFF]);
    let response: PublicIpcResponse =
        read_postcard(&mut connect(&server.socket, &frame).await).await;
    assert!(matches!(
        response.payload,
        PublicIpcPayload::Error { code, .. } if code == "bad_postcard"
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_v4_subscription_pushes_each_new_snapshot() {
    let server = Server::start(Some(MockVerifier::new(Signature::Menubar))).await;
    let subscribe = envelope(PublicIpcRequest::Subscribe { since_seq: 0 }, None);
    let mut json = connect(&server.socket, &json_line(&subscribe)).await;
    let mut postcard = connect(&server.socket, &encode_postcard_frame(&subscribe).unwrap()).await;

    let sequence = |response: PublicIpcResponse| {
        assert!(response.ok);
        assert_eq!(response.protocol_version, PROTOCOL_VERSION_V4);
        assert!(response.idempotency_key.is_empty());
        match response.payload {
            PublicIpcPayload::Snapshot(snapshot) => snapshot.snapshot_seq,
            other => panic!("{other:?}"),
        }
    };
    let first_json = sequence(read_json(&mut json).await);
    let first_postcard = sequence(read_postcard(&mut postcard).await);

    let usage = PublicIpcRequest::RecordFlowUsage {
        owner_id: OWNER.into(),
        video_delta: 1,
        music_delta: 0,
        note: "test".into(),
    };
    assert_eq!(server.outcome(usage, None).await, "ok");
    assert!(sequence(read_json(&mut json).await) > first_json);
    assert!(sequence(read_postcard(&mut postcard).await) > first_postcard);
}

#[tokio::test(flavor = "multi_thread")]
async fn v3_mutating_requests_are_refused_on_the_socket() {
    let server = Server::start(Some(MockVerifier::new(Signature::Menubar))).await;

    let read_requests = [
        IpcRequest::Ping,
        IpcRequest::GetSnapshot,
        IpcRequest::Search {
            query: "ultra".into(),
            limit: 5,
        },
    ];
    for req in read_requests {
        let envelope = IpcEnvelope {
            protocol_version: PROTOCOL_VERSION,
            idempotency_key: "v3-ro".into(),
            caller: "test".into(),
            request: req,
        };
        let by_json: IpcResponse = json_call(&server.socket, &envelope).await;
        let by_postcard: IpcResponse = postcard_call(&server.socket, &envelope).await;
        assert!(by_json.ok);
        assert!(by_postcard.ok);
    }

    let write_requests = [
        IpcRequest::RequestLease {
            account_id: Some("per".into()),
            owner_id: OWNER.into(),
            accelerator: Accelerator::L4Ada,
            ttl_s: Seconds(60),
            tail_s: None,
            job_label: "v3-bypass".into(),
            replacing_lease_id: None,
        },
        IpcRequest::RequestStop {
            lease_id: None,
            reason: "v3-stop".into(),
        },
        IpcRequest::StopTargets {
            lease_ids: vec!["lease-1".into()],
            reason: "v3-stop".into(),
        },
        IpcRequest::ConfirmRelease {
            lease_id: "lease-1".into(),
            confirmed_wall_s: T0,
        },
        IpcRequest::FinalizeSettlement {
            lease_id: "lease-1".into(),
        },
        IpcRequest::ClearReconciliation {
            note: "v3-clear".into(),
        },
        IpcRequest::RecordBalanceRefresh {
            account_id: Some("per".into()),
            balance_mcu: MilliCu(750_000),
            observed_wall_s: T0,
            oldest_tranche_age_days: 1,
        },
        IpcRequest::RecordGate {
            gate_id: "G1".into(),
            status: GateStatus::Pass,
            evidence_summary: "spoof".into(),
            detail: "spoof".into(),
        },
        IpcRequest::RunLocalProbes,
        IpcRequest::TriggerReconcile,
        IpcRequest::SyncTelemetry,
        IpcRequest::SyncTelemetryWait,
        IpcRequest::RecordFlowUsage {
            owner_id: OWNER.into(),
            video_delta: 1,
            music_delta: 0,
            note: "spoof".into(),
        },
        IpcRequest::RecordGcpSpend {
            account_id: Some("per".into()),
            owner_id: OWNER.into(),
            project_id: "proj".into(),
            route: "test".into(),
            cost_uusd: MicroUsd(1),
        },
        IpcRequest::RefreshColab,
        IpcRequest::RefreshColabAccount {
            profile_id: "per".into(),
        },
        IpcRequest::UpsertAccount {
            profile_id: "rogue".into(),
            alias: "Rogue".into(),
            short_code: "RG".into(),
            colab_auth: ColabAuth::Oauth,
            keychain_service: "svc".into(),
            keychain_account: "acct".into(),
            gcp_project_id: None,
            bq_billing_table: None,
            gcloud_config: None,
            adc_credentials_path: None,
            enabled: true,
        },
        IpcRequest::SetActiveAgyAccount {
            profile_id: "lsc".into(),
        },
    ];

    for req in write_requests {
        let envelope = IpcEnvelope {
            protocol_version: PROTOCOL_VERSION,
            idempotency_key: "v3-wr".into(),
            caller: "test".into(),
            request: req,
        };
        let by_json: IpcResponse = json_call(&server.socket, &envelope).await;
        let by_postcard: IpcResponse = postcard_call(&server.socket, &envelope).await;
        for response in [by_json, by_postcard] {
            assert!(!response.ok);
            assert_eq!(response.idempotency_key, "v3-wr");
            assert!(
                matches!(
                    response.payload,
                    IpcPayload::Error { ref code, .. } if code == "v3_write_disabled"
                ),
                "{response:?}"
            );
        }
    }
}

/// A runtime of a settled lease is back, and the daemon gets the termination signal while a
/// signed client reads the account. The count must hold what that read finds.
#[tokio::test(flavor = "multi_thread")]
async fn a_shutdown_waits_for_the_request_that_finds_a_reappeared_runtime() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    let runtime = harness.lease(&lease).unwrap().runtime_id.unwrap();
    harness.stop(&lease).await;
    harness.stop_worker().step().await;
    harness.clock.advance(1_200);
    harness.settle().await;
    assert_eq!(harness.daemon.open_lease_count().await.unwrap(), 0);

    let dir = scratch();
    let socket = dir.join("d.sock");
    let (ipc_shutdown, receiver) = watch::channel(false);
    let (path, daemon) = (socket.clone(), harness.daemon.clone());
    let verifier = MockVerifier::new(Signature::Cli);
    let ipc = tokio::spawn(async move {
        serve_unix_ipc_with_verifier(&path, daemon, receiver, verifier)
            .await
            .unwrap();
    });
    while UnixStream::connect(&socket).await.is_err() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Neither an idle connection, half a request nor a subscription holds up the shutdown.
    let _idle = UnixStream::connect(&socket).await.unwrap();
    let _partial = connect(&socket, b"{\"protocol_version\":").await;
    let subscribe = envelope(PublicIpcRequest::Subscribe { since_seq: 0 }, None);
    let _subscriber = connect(&socket, &json_line(&subscribe)).await;

    harness.sim.add_runtime(&runtime, "VARIANT_GPU", "L4");
    harness.sim.inject_once(
        Route::ListRuntimes,
        Fault::Delay(Duration::from_millis(600)),
    );
    let lists = harness.sim.requests_for(Route::ListRuntimes).len();
    let refresh = envelope(
        PublicIpcRequest::RefreshColabAccount {
            profile_id: PROFILE.into(),
        },
        None,
    );
    let mut client = connect(&socket, &json_line(&refresh)).await;
    while harness.sim.requests_for(Route::ListRuntimes).len() == lists {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let tasks = DaemonTasks {
        ipc_shutdown,
        ipc,
        listeners: Vec::new(),
        worker_shutdown: watch::channel(false).0,
        workers: Vec::new(),
    };
    // The client reads while the daemon ends, as the menu bar app does: a snapshot does not fit
    // the buffer of the socket.
    let shutdown = tokio::time::timeout(
        Duration::from_secs(5),
        drain_and_close(harness.daemon.clone(), tasks),
    );
    let (open, reply) = tokio::join!(shutdown, read_json::<PublicIpcResponse>(&mut client));
    assert_eq!(open.expect("a connection held up the shutdown"), Some(1));
    assert!(reply.ok, "{:?}", reply.payload);
    std::fs::remove_dir_all(dir).unwrap();
}
