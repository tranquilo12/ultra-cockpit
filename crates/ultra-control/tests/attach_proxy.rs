//! The loopback Jupyter proxy: relay, redaction, lease gate, token refresh and teardown.

mod common;

use std::path::Path;
use std::time::Duration;

use common::{Harness, PROFILE, T0};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use ultra_contract::{GateStatus, PublicIpcPayload, PublicIpcRequest, RuntimeConnectionView};
use ultra_control::runtime::DaemonHandle;
use ultra_domain::{AdmissionPolicy, LeaseState};
use ultra_engine::CockpitEngine;
use ultra_provider::simulator::{Fault, G4_PASS_REPORT, KernelScript, PROXY_TOKEN, Route};
use ultra_provider::{ProviderError, ProxyWebSocket, ProxyWsMessage};
use ultra_store::{
    GATE_POLICY_REV, GateEvidenceRecord, LedgerKind, LedgerWriter, OpenMode, TrustedGateSource,
};
use uuid::Uuid;

/// Longest wait for anything that must happen.
const LIMIT: Duration = Duration::from_secs(5);
/// Largest request body that the proxy takes.
const BODY_LIMIT: usize = 4 << 20;

/// A calibrated harness with one active lease whose kernel prints `line`.
async fn active(line: &str) -> (Harness, String) {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    harness
        .sim
        .set_kernel_script(KernelScript::Report(line.into()));
    (harness, lease)
}

async fn connect(harness: &Harness, lease: &str) -> RuntimeConnectionView {
    let response = harness
        .send(PublicIpcRequest::ConnectRuntime {
            lease_id: lease.into(),
        })
        .await;
    match response.payload {
        PublicIpcPayload::ConnectionReady(view) => view,
        other => panic!("no connection: {other:?}"),
    }
}

/// `ConnectRuntime` refuses, and it reads no connection data.
async fn assert_connect_refused(harness: &Harness, lease: &str) {
    let reads = harness.sim.requests_for(Route::GetRuntime).len();
    let response = harness
        .send(PublicIpcRequest::ConnectRuntime {
            lease_id: lease.into(),
        })
        .await;
    match response.payload {
        PublicIpcPayload::Error { code, .. } => assert_eq!(code, "rejected"),
        other => panic!("not refused: {other:?}"),
    }
    assert_eq!(harness.sim.requests_for(Route::GetRuntime).len(), reads);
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

fn kernels(view: &RuntimeConnectionView) -> String {
    format!("{}/api/kernels", view.loopback_url)
}

fn sessions(view: &RuntimeConnectionView) -> String {
    format!("{}/api/sessions", view.loopback_url)
}

async fn post(url: &str) -> Result<u16, reqwest::Error> {
    Ok(http().post(url).body("{}").send().await?.status().as_u16())
}

/// The proxy gave nothing: the connection failed, or the proxy refused the request.
async fn assert_shut(url: &str) {
    match post(url).await {
        Ok(status) => assert!(matches!(status, 401 | 403), "{url} gave {status}"),
        Err(error) => assert!(!error.is_timeout(), "{url} did not answer"),
    }
}

/// Wait until the listener of this session is gone. A new owner of the port gives `401`.
async fn assert_listener_gone(url: &str) {
    let gone = async {
        loop {
            match post(url).await {
                Err(error) if error.is_connect() => return,
                Ok(401) => return,
                _ => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    };
    timeout(LIMIT, gone)
        .await
        .expect("the listener stayed open");
}

async fn create_kernel(view: &RuntimeConnectionView) -> String {
    let response = http().post(kernels(view)).send().await.unwrap();
    assert_eq!(response.status(), 201);
    response.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn socket_url(view: &RuntimeConnectionView, kernel: &str) -> String {
    let base = view.loopback_url.replacen("http", "ws", 1);
    format!("{base}/api/kernels/{kernel}/channels?session_id=test")
}

async fn open(view: &RuntimeConnectionView, kernel: &str) -> ProxyWebSocket {
    ProxyWebSocket::connect_loopback(&socket_url(view, kernel))
        .await
        .unwrap()
}

async fn open_error(url: &str) -> Option<ProviderError> {
    ProxyWebSocket::connect_loopback(url).await.err()
}

fn execute_request(id: &str, code: &str) -> ProxyWsMessage {
    let request = json!({
        "header": {"msg_id": id, "msg_type": "execute_request", "version": "5.3"},
        "parent_header": {},
        "metadata": {},
        "content": {"code": code, "silent": false},
        "channel": "shell",
    });
    ProxyWsMessage::Text(request.to_string())
}

/// Run `code` and return its standard output, after the reply and the idle status. The fake
/// kernel takes one request on each socket.
async fn execute(socket: &mut ProxyWebSocket, code: &str) -> String {
    let id = Uuid::new_v4().simple().to_string();
    socket.send(execute_request(&id, code)).await.unwrap();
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
            Some("execute_reply") => {
                assert_eq!(message["content"]["status"], "ok");
                replied = true;
            }
            Some("status") => idle = message["content"]["execution_state"] == "idle",
            _ => {}
        }
    }
    stdout
}

/// The proxy closes the socket, with no more kernel output.
async fn assert_closed(socket: &mut ProxyWebSocket) {
    let frame = timeout(LIMIT, socket.recv())
        .await
        .expect("the socket stayed open");
    assert_eq!(frame, Ok(Some(ProxyWsMessage::Close)));
}

/// A close from the client ends with the full WebSocket handshake.
async fn close_cleanly(mut socket: ProxyWebSocket) {
    socket.close().await.unwrap();
    loop {
        match timeout(LIMIT, socket.recv()).await.unwrap().unwrap() {
            Some(ProxyWsMessage::Close) => {}
            None => return,
            Some(other) => panic!("frame after close: {other:?}"),
        }
    }
}

fn requests_to(harness: &Harness, prefix: &str) -> usize {
    harness
        .sim
        .requests()
        .iter()
        .filter(|request| request.path.starts_with(prefix))
        .count()
}

/// Requests that reached the runtime's Jupyter server.
fn proxied(harness: &Harness) -> usize {
    requests_to(harness, "/proxy/")
}

fn ledger_bytes(db: &Path) -> Vec<u8> {
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    let mut bytes = std::fs::read(db).unwrap();
    bytes.extend(std::fs::read(wal).unwrap_or_default());
    bytes
}

fn holds(bytes: &[u8], text: &str) -> bool {
    bytes
        .windows(text.len())
        .any(|part| part == text.as_bytes())
}

fn record_g4(writer: &mut LedgerWriter, status: GateStatus, evidence_hash: &str) {
    let subject = writer
        .list_accounts()
        .unwrap()
        .into_iter()
        .find(|a| a.profile_id == PROFILE)
        .and_then(|a| a.verified_subject_id)
        .unwrap();
    writer
        .record_gate_evidence_v6(&GateEvidenceRecord {
            profile_id: PROFILE,
            gate_id: "G4",
            status,
            tail_s_unlocked: None,
            evidence_summary: "seeded",
            detail: "test",
            verified_wall_s: T0,
            verified_subject_id: &subject,
            hardware_key: None,
            image_version: Some("sim-image-1"),
            policy_rev: GATE_POLICY_REV,
            expires_wall_s: Some(T0 + 86_400),
            evidence_hash,
            source: TrustedGateSource::DaemonInternal,
        })
        .unwrap();
}

/// A `GetRuntime` reply with a chosen proxy path and token end. The fake stamps `expireTime`
/// from the host clock, and the daemon here reads the test clock.
fn connection_reply(harness: &Harness, path: &str, expire_time: &str) -> Fault {
    let body = json!({
        "name": harness.sim.runtime_names()[0],
        "version": "sim-image-1",
        "connectionInfo": {
            "url": format!("{}{path}", harness.sim.origin()),
            "token": PROXY_TOKEN,
            "expireTime": expire_time,
        },
    });
    Fault::Reply {
        status: 200,
        body: body.to_string(),
    }
}

#[tokio::test]
async fn relays_http_and_websocket_and_keeps_the_upstream_private() {
    let (harness, lease) = active("hello from the runtime").await;
    let response = harness
        .send(PublicIpcRequest::ConnectRuntime { lease_id: lease })
        .await;
    assert!(response.ok, "{:?}", response.payload);
    let PublicIpcPayload::ConnectionReady(view) = &response.payload else {
        panic!("no connection: {:?}", response.payload);
    };
    assert!(view.loopback_url.starts_with("http://127.0.0.1:"));
    assert!(
        view.loopback_url
            .ends_with(&format!("/s/{}", view.local_session_id))
    );

    let created = http()
        .post(kernels(view))
        .header("referer", &view.loopback_url)
        .header("authorization", "token from-the-client")
        .header("origin", "http://127.0.0.1:8888")
        .json(&json!({"name": "python3"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let reply_headers = format!("{:?}", created.headers());
    let reply_body = created.text().await.unwrap();
    let kernel = serde_json::from_str::<Value>(&reply_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let mut socket = open(view, &kernel).await;
    let stdout = execute(&mut socket, "print('relay')").await;
    assert_eq!(stdout, "hello from the runtime\n");
    assert_eq!(
        harness.sim.executed_code().last().map(String::as_str),
        Some("print('relay')")
    );
    close_cleanly(socket).await;

    // The runtime got the proxy token and none of the local headers.
    let upstream = harness.sim.requests_for(Route::CreateKernel).pop().unwrap();
    assert_eq!(
        upstream.header("x-colab-runtime-proxy-token"),
        Some(PROXY_TOKEN)
    );
    for name in ["referer", "authorization", "origin"] {
        assert_eq!(upstream.header(name), None, "{name} went upstream");
    }

    let seen = [
        serde_json::to_string(&response).unwrap(),
        serde_json::to_string(&harness.snapshot()).unwrap(),
        String::from_utf8(
            harness
                .daemon
                .latest_snapshot_bundle()
                .snapshot_json()
                .to_vec(),
        )
        .unwrap(),
        reply_headers,
        reply_body,
    ];
    for text in &seen {
        assert!(!text.contains(PROXY_TOKEN), "{text}");
        assert!(!text.contains(harness.sim.origin()), "{text}");
    }
    let ledger = ledger_bytes(&harness.db);
    // The search does see the connection row, so the two absences below mean something.
    assert!(holds(&ledger, &view.loopback_url));
    assert!(!holds(&ledger, PROXY_TOKEN));
    assert!(!holds(&ledger, harness.sim.origin()));
}

#[tokio::test]
async fn a_request_outside_the_session_reaches_nothing() {
    let (harness, lease) = active("unused").await;
    let view = connect(&harness, &lease).await;
    let (origin, session) = view.loopback_url.split_once("/s/").unwrap();
    let before = proxied(&harness);

    for path in [
        "/api/kernels".to_string(),
        "/s/sess-0000/api/kernels".to_string(),
        format!("/s/{session}"),
        format!("/s/{session}x/api/kernels"),
    ] {
        assert_eq!(
            post(&format!("{origin}{path}")).await.unwrap(),
            401,
            "{path}"
        );
    }
    let wrong = format!(
        "{}/s/sess-0000/api/kernels/kernel-1/channels",
        origin.replacen("http", "ws", 1)
    );
    assert_eq!(open_error(&wrong).await, Some(ProviderError::Unauthorized));

    let foreign = http()
        .post(kernels(&view))
        .header("origin", "https://example.invalid")
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), 403);
    let trace = http()
        .request(reqwest::Method::TRACE, kernels(&view))
        .send()
        .await
        .unwrap();
    assert_eq!(trace.status(), 405);
    let large = http()
        .post(kernels(&view))
        .body(vec![b'x'; BODY_LIMIT + 1])
        .send()
        .await
        .unwrap();
    assert_eq!(large.status(), 413);
    let encoded = format!("{}/api/contents/a%2fb", view.loopback_url);
    assert_eq!(post(&encoded).await.unwrap(), 400);

    assert_eq!(proxied(&harness), before);

    // 3 MiB is above the 2 MiB default of the web framework and below the limit of the proxy.
    // The fake reads at most 1 MiB, so only the refusal by the proxy is certain to be absent.
    let medium = http()
        .post(kernels(&view))
        .body(vec![b'x'; 3 << 20])
        .send()
        .await
        .unwrap();
    assert_ne!(medium.status(), 413);
    assert_eq!(proxied(&harness), before + 1);
}

#[tokio::test]
async fn connect_needs_an_active_lease_with_a_current_g4_pass() {
    let mut harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(3_600).await;
    assert_connect_refused(&harness, &lease).await;

    harness
        .sim
        .inject_once(Route::CreateKernel, Fault::Unavailable);
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Starting));
    assert!(harness.lease(&lease).unwrap().runtime_id.is_some());
    assert_connect_refused(&harness, &lease).await;

    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    // The lease stays active, so only the gate can refuse here.
    harness
        .with_ledger(|writer| record_g4(writer, GateStatus::Fail, "g4-fail"))
        .await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    assert_connect_refused(&harness, &lease).await;

    harness
        .with_ledger(|writer| record_g4(writer, GateStatus::Pass, "g4-pass"))
        .await;
    connect(&harness, &lease).await;
}

#[tokio::test]
async fn a_latched_stop_closes_the_gate_without_any_proxy_signal() {
    let (harness, lease) = active("ran").await;
    let view = connect(&harness, &lease).await;
    // The fake has no session API. Its `404` shows that the request reached it.
    assert_eq!(post(&sessions(&view)).await.unwrap(), 404);
    assert_eq!(requests_to(&harness, "/proxy/api/sessions"), 1);
    let kernel = create_kernel(&view).await;
    execute(&mut open(&view, &kernel).await, "before the stop").await;
    // The fake kernel takes one request on each socket, so this one has not used its turn.
    let mut idle = open(&view, &kernel).await;
    execute(&mut open(&view, &kernel).await, "also before the stop").await;

    // A second ledger connection records the stop, so nothing tells the proxy.
    LedgerWriter::open_file_with_kind(
        &harness.db,
        OpenMode::CreateOrOpen,
        LedgerKind::Simulation,
        harness.now(),
    )
    .unwrap()
    .record_stop_selected(
        "external-stop",
        std::slice::from_ref(&lease),
        "test",
        harness.now(),
    )
    .unwrap();

    let (before, executed) = (proxied(&harness), harness.sim.executed_code().len());
    assert_eq!(post(&sessions(&view)).await.unwrap(), 403);
    assert_eq!(post(&kernels(&view)).await.unwrap(), 403);
    assert_eq!(
        open_error(&socket_url(&view, &kernel)).await,
        Some(ProviderError::Status {
            status: 403,
            rpc_status: None
        })
    );
    // The socket that is already open cannot run code.
    idle.send(execute_request("late", "after the stop"))
        .await
        .unwrap();
    assert_closed(&mut idle).await;
    assert_eq!(proxied(&harness), before);
    assert_eq!(harness.sim.executed_code().len(), executed);
}

#[tokio::test]
async fn a_lease_past_its_deadline_causes_no_upstream_request() {
    let (harness, lease) = active("unused").await;
    // The token ends at T0 + 600, so a request after that would need a refresh.
    harness.sim.inject_once(
        Route::GetRuntime,
        connection_reply(&harness, "/proxy", "2026-12-16T05:56:40Z"),
    );
    let view = connect(&harness, &lease).await;
    // No reaper runs, so the ledger still shows an active lease with no stop.
    harness.clock.advance(3_601);
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));

    let reads = harness.sim.requests_for(Route::GetRuntime).len();
    let before = proxied(&harness);
    assert_eq!(post(&sessions(&view)).await.unwrap(), 403);
    assert_eq!(post(&kernels(&view)).await.unwrap(), 403);
    assert_eq!(
        open_error(&socket_url(&view, "kernel-9")).await,
        Some(ProviderError::Status {
            status: 403,
            rpc_status: None
        })
    );
    assert_eq!(harness.sim.requests_for(Route::GetRuntime).len(), reads);
    assert_eq!(proxied(&harness), before);
}

#[tokio::test]
async fn ten_reconnects_create_no_runtime() {
    let (harness, lease) = active("ran").await;
    let view = connect(&harness, &lease).await;
    let kernel = create_kernel(&view).await;
    let executed = harness.sim.executed_code().len();
    for round in 0..10 {
        let mut socket = open(&view, &kernel).await;
        let code = format!("round = {round}");
        assert_eq!(execute(&mut socket, &code).await, "ran\n");
        assert_eq!(harness.sim.executed_code().last(), Some(&code));
        close_cleanly(socket).await;
    }
    assert_eq!(harness.sim.executed_code().len(), executed + 10);
    assert_eq!(harness.sim.requests_for(Route::CreateRuntime).len(), 1);
    assert_eq!(harness.sim.runtime_names().len(), 1);
}

#[tokio::test]
async fn disconnect_keeps_the_runtime_and_a_stop_tears_the_proxy_down() {
    let (harness, lease) = active("ran").await;
    let first = connect(&harness, &lease).await;
    let second = connect(&harness, &lease).await;
    assert_ne!(first.local_session_id, second.local_session_id);
    let kernel = create_kernel(&first).await;
    let mut first_socket = open(&first, &kernel).await;
    let mut second_socket = open(&second, &kernel).await;
    execute(&mut first_socket, "one").await;
    execute(&mut second_socket, "two").await;

    let response = harness
        .send(PublicIpcRequest::Disconnect {
            lease_id: lease.clone(),
            connection_id: Some(first.local_session_id.clone()),
        })
        .await;
    match response.payload {
        PublicIpcPayload::Ack { message } => {
            assert!(message.starts_with("Closed 1 connection(s)"), "{message}");
        }
        other => panic!("no acknowledgement: {other:?}"),
    }
    assert_closed(&mut first_socket).await;
    let before = proxied(&harness);
    assert_shut(&kernels(&first)).await;
    assert_shut(&sessions(&first)).await;
    assert!(open_error(&socket_url(&first, &kernel)).await.is_some());
    assert_listener_gone(&kernels(&first)).await;
    assert_eq!(proxied(&harness), before);
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    // The other session of the same lease still works.
    execute(&mut open(&second, &kernel).await, "three").await;

    // A new connection after the disconnect is a new session.
    let third = connect(&harness, &lease).await;
    assert_ne!(third.local_session_id, first.local_session_id);
    assert_ne!(third.local_session_id, second.local_session_id);
    let mut third_socket = open(&third, &kernel).await;
    execute(&mut third_socket, "four").await;

    let before = proxied(&harness);
    assert!(harness.stop(&lease).await.ok);
    assert_closed(&mut third_socket).await;
    assert_shut(&kernels(&third)).await;
    assert_shut(&sessions(&third)).await;
    assert!(open_error(&socket_url(&third, &kernel)).await.is_some());
    assert_listener_gone(&kernels(&third)).await;
    assert_closed(&mut second_socket).await;
    assert_shut(&kernels(&second)).await;
    assert_shut(&sessions(&second)).await;
    assert!(open_error(&socket_url(&second, &kernel)).await.is_some());
    assert_listener_gone(&kernels(&second)).await;
    assert_eq!(proxied(&harness), before);
    assert_ne!(harness.state(&lease), Some(LeaseState::Active));
    assert_connect_refused(&harness, &lease).await;
}

/// `Disconnect` without an ID, and the stop path of the sleep policy, the reaper and the
/// orchestrator.
#[tokio::test]
async fn disconnect_all_and_a_policy_stop_close_the_sessions() {
    let (harness, lease) = active("ran").await;
    let first = connect(&harness, &lease).await;
    let second = connect(&harness, &lease).await;
    let kernel = create_kernel(&first).await;
    let mut first_socket = open(&first, &kernel).await;
    let mut second_socket = open(&second, &kernel).await;

    let response = harness
        .send(PublicIpcRequest::Disconnect {
            lease_id: lease.clone(),
            connection_id: None,
        })
        .await;
    assert!(response.ok);
    assert_closed(&mut first_socket).await;
    assert_closed(&mut second_socket).await;

    let third = connect(&harness, &lease).await;
    let mut socket = open(&third, &kernel).await;
    execute(&mut socket, "before sleep").await;
    harness
        .daemon
        .request_power_sleep_stop(vec![lease])
        .await
        .unwrap();
    assert_closed(&mut socket).await;
    assert_listener_gone(&kernels(&third)).await;
}

#[tokio::test]
async fn shutdown_and_the_last_dropped_handle_close_the_proxies() {
    let (harness, lease) = active("ran").await;
    let view = connect(&harness, &lease).await;
    let kernel = create_kernel(&view).await;
    let mut socket = open(&view, &kernel).await;
    execute(&mut socket, "run").await;
    harness.daemon.shutdown().await;
    assert_closed(&mut socket).await;
    assert_listener_gone(&kernels(&view)).await;

    let (mut harness, lease) = active("ran").await;
    let view = connect(&harness, &lease).await;
    let kernel = create_kernel(&view).await;
    let mut socket = open(&view, &kernel).await;
    execute(&mut socket, "run").await;
    let spare = DaemonHandle::spawn(CockpitEngine::new(
        LedgerWriter::open_in_memory(T0).unwrap(),
        AdmissionPolicy::default(),
    ))
    .unwrap();
    // The proxy tasks hold handles too. Those must not keep the proxies alive.
    drop(std::mem::replace(&mut harness.daemon, spare));
    assert_closed(&mut socket).await;
    assert_listener_gone(&kernels(&view)).await;
}

#[tokio::test]
async fn a_token_near_its_end_is_fetched_again_in_the_same_session() {
    let (harness, lease) = active("unused").await;
    assert_eq!(harness.now(), T0);
    // The first client points at a path with no Jupyter server. It ends at T0 + 600.
    harness.sim.inject_once(
        Route::GetRuntime,
        connection_reply(&harness, "/old-proxy", "2026-12-16T05:56:40Z"),
    );
    let view = connect(&harness, &lease).await;
    let reads = harness.sim.requests_for(Route::GetRuntime).len();

    // 121 s are left: the first client stays.
    harness.clock.advance(479);
    assert_eq!(post(&kernels(&view)).await.unwrap(), 404);
    assert_eq!(requests_to(&harness, "/old-proxy/api/kernels"), 1);
    assert_eq!(harness.sim.requests_for(Route::GetRuntime).len(), reads);

    // 120 s are left: one read gives a new client, which ends at T0 + 4000.
    harness.clock.advance(1);
    harness.sim.inject_once(
        Route::GetRuntime,
        connection_reply(&harness, "/proxy", "2026-12-16T06:53:20Z"),
    );
    assert_eq!(post(&kernels(&view)).await.unwrap(), 201);
    assert_eq!(post(&kernels(&view)).await.unwrap(), 201);
    assert_eq!(harness.sim.requests_for(Route::GetRuntime).len(), reads + 1);
    assert_eq!(requests_to(&harness, "/old-proxy/"), 1);
}

#[tokio::test]
async fn a_failed_refresh_keeps_a_valid_token_and_drops_an_ended_one() {
    let (harness, lease) = active("unused").await;
    // It ends at T0 + 60, so the first request already asks for a new one.
    harness.sim.inject_once(
        Route::GetRuntime,
        connection_reply(&harness, "/old-proxy", "2026-12-16T05:47:40Z"),
    );
    let view = connect(&harness, &lease).await;
    harness.sim.inject(Route::GetRuntime, Fault::Unavailable);
    assert_eq!(post(&kernels(&view)).await.unwrap(), 404);
    assert_eq!(requests_to(&harness, "/old-proxy/"), 1);

    harness.clock.advance(60);
    assert_eq!(post(&kernels(&view)).await.unwrap(), 502);
    assert_eq!(requests_to(&harness, "/old-proxy/"), 1);

    harness.sim.clear_faults();
    assert_eq!(post(&kernels(&view)).await.unwrap(), 201);
}

#[tokio::test]
async fn a_request_that_waits_for_a_refresh_sees_a_stop_that_lands_meanwhile() {
    let (harness, lease) = active("unused").await;
    // It ends at T0 + 60, so the first request reads the connection data again.
    harness.sim.inject_once(
        Route::GetRuntime,
        connection_reply(&harness, "/old-proxy", "2026-12-16T05:47:40Z"),
    );
    let view = connect(&harness, &lease).await;
    harness
        .sim
        .inject_once(Route::GetRuntime, Fault::Delay(Duration::from_millis(600)));
    let before = proxied(&harness);
    let send = |url: String| tokio::spawn(async move { post(&url).await.unwrap() });
    let refreshes = send(kernels(&view));
    let waits = send(kernels(&view));
    // Both passed the first lease read. One reads from the provider and one waits for it.
    tokio::time::sleep(Duration::from_millis(200)).await;
    LedgerWriter::open_file_with_kind(
        &harness.db,
        OpenMode::CreateOrOpen,
        LedgerKind::Simulation,
        harness.now(),
    )
    .unwrap()
    .record_stop_selected(
        "external-stop",
        std::slice::from_ref(&lease),
        "test",
        harness.now(),
    )
    .unwrap();
    assert_eq!(refreshes.await.unwrap(), 403);
    assert_eq!(waits.await.unwrap(), 403);
    assert_eq!(proxied(&harness), before);
    assert_eq!(requests_to(&harness, "/old-proxy/"), 0);
}

#[tokio::test]
async fn connection_data_without_an_image_version_opens_no_session() {
    let (harness, lease) = active("unused").await;
    harness.sim.set_image_version("");
    let response = harness
        .send(PublicIpcRequest::ConnectRuntime { lease_id: lease })
        .await;
    match response.payload {
        PublicIpcPayload::Error { code, .. } => assert_eq!(code, "rejected"),
        other => panic!("not refused: {other:?}"),
    }
}

#[tokio::test]
async fn another_image_closes_the_session_although_the_next_read_fails() {
    // The provider can change the version, or it can stop to report one.
    for version in ["sim-image-2", ""] {
        let (harness, lease) = active("unused").await;
        // It ends at T0 + 60, so each request reads the connection data again.
        harness.sim.set_proxy_expire_wall_s(harness.now() + 60);
        let view = connect(&harness, &lease).await;
        let kernel = create_kernel(&view).await;
        let mut socket = open(&view, &kernel).await;
        // The reply shows that the upstream socket is open, so the revocation must close it.
        execute(&mut socket, "print(1)").await;

        harness.sim.set_image_version(version);
        assert_eq!(post(&kernels(&view)).await.unwrap(), 403, "{version:?}");
        assert_closed(&mut socket).await;

        // A read that fails would let the old client through, if the session still lived.
        harness.sim.set_image_version("sim-image-1");
        harness
            .sim
            .inject_once(Route::GetRuntime, Fault::Unavailable);
        let before = proxied(&harness);
        assert_shut(&kernels(&view)).await;
        assert_listener_gone(&kernels(&view)).await;
        assert!(open_error(&socket_url(&view, &kernel)).await.is_some());
        assert_eq!(proxied(&harness), before, "{version:?}");
    }
}

/// A request on this session whose body does not end.
async fn pending_upload(view: &RuntimeConnectionView) -> TcpStream {
    let rest = view.loopback_url.strip_prefix("http://").unwrap();
    let (address, path) = rest.split_once('/').unwrap();
    let mut stream = TcpStream::connect(address).await.unwrap();
    let head = format!(
        "POST /{path}/api/kernels HTTP/1.1\r\nHost: {address}\r\nContent-Length: 100\r\n\r\n{{"
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream
}

/// The status line of the reply.
async fn status_line(mut stream: TcpStream) -> String {
    let mut reply = [0; 64];
    let read = timeout(LIMIT, stream.read(&mut reply))
        .await
        .expect("no reply")
        .unwrap();
    let text = String::from_utf8_lossy(&reply[..read]).into_owned();
    text.lines().next().unwrap_or_default().to_string()
}

#[tokio::test]
async fn an_image_change_closes_every_session_of_the_lease_until_a_new_g4() {
    let (harness, lease) = active("unused").await;
    // Each request of a token with 60 s left reads the connection data again.
    harness.sim.set_proxy_expire_wall_s(harness.now() + 60);
    let first = connect(&harness, &lease).await;
    let second = connect(&harness, &lease).await;
    let mut sockets = Vec::new();
    for view in [&first, &second] {
        let kernel = create_kernel(view).await;
        let mut socket = open(view, &kernel).await;
        execute(&mut socket, "print(1)").await;
        sockets.push(socket);
    }
    let uploads = [pending_upload(&first).await, pending_upload(&second).await];
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Only the first session asks the provider and so sees the other image.
    harness.sim.set_image_version("sim-image-2");
    assert_eq!(post(&kernels(&first)).await.unwrap(), 403);

    for socket in &mut sockets {
        assert_closed(socket).await;
    }
    for upload in uploads {
        assert_eq!(status_line(upload).await, "HTTP/1.1 403 Forbidden");
    }
    for view in [&first, &second] {
        assert_shut(&kernels(view)).await;
        assert_listener_gone(&kernels(view)).await;
    }
    assert_eq!(harness.state(&lease), Some(LeaseState::Unknown));
    assert_connect_refused(&harness, &lease).await;

    // A G4 of the new image makes the lease attachable again.
    harness
        .sim
        .set_kernel_script(KernelScript::Report(G4_PASS_REPORT.into()));
    let probes = harness.sim.executed_code().len();
    harness.orchestrator().step().await;
    assert_eq!(harness.sim.executed_code().len(), probes + 1);
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    connect(&harness, &lease).await;
}
