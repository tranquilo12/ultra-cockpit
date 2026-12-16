//! Standardized Frontier Backend Benchmark Harness (`ultra-bench`).
//!
//! Measures M1–M10 apples-to-apples across optimization waves and emits structured JSON.
//! Never mutates `~/.local/share/ultra-cockpit/cockpit.db`; all DB/IPC benchmarks run in
//! isolated temporary directories that are removed on exit.

use std::collections::BTreeMap;
use std::future::Future;
use std::hint::black_box;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::sync::watch;
use ultra_contract::{
    CockpitSnapshot, DoctorReport, GateStatus, HumanAuthProof, IPC_MAGIC, IpcEnvelope, IpcRequest,
    IpcResponse, MAX_IPC_FRAME_BYTES, PROTOCOL_VERSION, PROTOCOL_VERSION_V4, PublicIpcEnvelope,
    PublicIpcPayload, PublicIpcRequest, RuntimeApprovalRequest, RuntimeLeaseRequest,
    decode_postcard_payload, encode_postcard_frame,
    shm::{StatusShmReader, StatusShmWriter},
};
use ultra_control::colab::{
    AsyncColabProvider, ProviderDispatchResult, run_outbox_worker_with_provider,
    run_settlement_watcher_with_provider,
};
use ultra_control::collectors::{
    ColabUsageReading, CollectorConfig, collect_agy_quota, collect_colab_api_status,
    collect_gcp_billing, collect_local_services, discover_bq_billing_table, resolve_gcp_project,
};
use ultra_control::gcp_http::GcpHttpClient;
use ultra_control::ipc::serve_unix_ipc;
use ultra_control::orchestrator::{Orchestrator, ProviderRuntime, observe_profile};
use ultra_control::runtime::{DaemonHandle, RuntimeServices};
use ultra_control::stop_worker::{StopWorker, run_stop_worker};
use ultra_domain::{
    Accelerator, AdmissionPolicy, BenchReceipt, HardwareCatalogEntry, HardwareSpecKey, LeaseState,
    MilliCu, Seconds, SleepPolicy, WorkloadProfile,
};
use ultra_engine::{CockpitEngine, HostMacClock, read_host_clock};
use ultra_gates::{run_host_doctor, synthetic_doctor_report};
use ultra_provider::MockKeychainReader;
use ultra_provider::simulator::{self, Route, Simulator};
use ultra_store::{
    GATE_POLICY_REV, GateEvidenceRecord, LedgerKind, LedgerWriter, OpenMode, TrustedGateSource,
    snapshot::read_snapshot_from_conn,
};

#[derive(Debug, Clone, Serialize)]
struct DistStats {
    iters: usize,
    min: f64,
    p50: f64,
    p95: f64,
    p99: f64,
    max: f64,
    mean: f64,
}

#[derive(Debug, Clone, Serialize)]
struct CloudStageReport {
    gcp_project_ms: f64,
    bq_discover_ms: f64,
    local_probes_ms: f64,
    agy_quota_ms: f64,
    gcp_billing_ms: f64,
    gcp_billing_live_rest_ms: Option<f64>,
    colab_api_ms: f64,
    gcp_rest_or_cli_ms: f64,
    total_wall_ms: f64,
    agy_ok: bool,
    bq_ok: bool,
    colab_ok: bool,
    local_up_count: usize,
}

/// One IPC v4 `StopSelected` against the loopback provider simulator. Each time is the median of
/// `iters` runs and starts when the request enters the daemon.
#[derive(Debug, Clone, Serialize)]
struct HttpDispatchBenchReport {
    iters: usize,
    /// The reply arrives: the stop is committed to the ledger file.
    durable_commit_ms: f64,
    /// The simulator has received the runtime delete request.
    first_outbound_bytes_ms: f64,
    /// The ledger records the removal that the replies of the simulator prove.
    provider_response_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
struct BenchReport {
    wave: String,
    timestamp_unix_s: i64,
    m1_clock_sample_ns: DistStats,
    m2_snapshot_read_inproc_ns: DistStats,
    m2b_actor_get_snapshot_us: DistStats,
    m3_uds_snapshot_rtt_us: DistStats,
    m3b_uds_persistent_rtt_us: Option<DistStats>,
    m3c_uds_push_wake_us: Option<DistStats>,
    m4_mmap_shm_read_ns: Option<DistStats>,
    m5_sqlite_snapshot_10k_us: DistStats,
    m6_host_doctor_cold_ms: f64,
    m6b_host_doctor_warm_ms: DistStats,
    m7_local_service_probes_ms: DistStats,
    m7b_local_service_offline_ms: DistStats,
    m8_stop_outbox_dispatch_ms: Option<f64>,
    m8_stop_simulation_ms: Option<f64>,
    m8_http_dispatch: Option<HttpDispatchBenchReport>,
    m9_settlement_unlock_lag_ms: Option<f64>,
    m9_implemented: bool,
    m10_cloud_cold: Option<CloudStageReport>,
    m10_cloud_warm: Option<CloudStageReport>,
}

fn summarize(mut samples: Vec<f64>) -> DistStats {
    if samples.is_empty() {
        return DistStats {
            iters: 0,
            min: 0.0,
            p50: 0.0,
            p95: 0.0,
            p99: 0.0,
            max: 0.0,
            mean: 0.0,
        };
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    let n = samples.len();
    let pct = |p: f64| -> f64 {
        let idx = ((n as f64 - 1.0) * p).round() as usize;
        samples[idx.min(n - 1)]
    };
    let sum: f64 = samples.iter().sum();
    DistStats {
        iters: n,
        min: samples[0],
        p50: pct(0.50),
        p95: pct(0.95),
        p99: pct(0.99),
        max: samples[n - 1],
        mean: sum / (n as f64),
    }
}

fn now_wall_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(_prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| (d.as_nanos() % 1_000_000) as u64)
            .unwrap_or(0);
        let dir = PathBuf::from(format!("/tmp/ub-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn bench_m1_clock() -> DistStats {
    for _ in 0..3 {
        let _ = black_box(read_host_clock());
    }
    let first = Instant::now();
    let _ = black_box(read_host_clock());
    let single_ms = first.elapsed().as_secs_f64() * 1_000.0;

    // If subprocess-bound (>0.2 ms), run 40 iterations; if native syscall/cached, run 2,000 x 64 batched ops
    // to eliminate macOS 24 MHz (41.67 ns) timer quantization.
    let mut samples = Vec::with_capacity(if single_ms > 0.2 { 40 } else { 2_000 });
    if single_ms > 0.2 {
        for _ in 0..40 {
            let t0 = Instant::now();
            let sample = black_box(read_host_clock());
            let dt = t0.elapsed().as_nanos() as f64;
            black_box(sample.uptime_ns);
            samples.push(dt);
        }
    } else {
        for _ in 0..2_000 {
            let t0 = Instant::now();
            for _ in 0..64 {
                let sample = black_box(read_host_clock());
                black_box(sample.uptime_ns);
            }
            let dt = t0.elapsed().as_nanos() as f64 / 64.0;
            samples.push(dt);
        }
    }
    summarize(samples)
}

fn read_binary_response(stream: &mut UnixStream) -> Result<IpcResponse, String> {
    let mut hdr = [0u8; 6];
    stream.read_exact(&mut hdr).map_err(|e| e.to_string())?;
    if hdr[0..2] != IPC_MAGIC {
        return Err("expected binary postcard IPC magic".into());
    }
    let len = u32::from_le_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;
    if len == 0 || len > MAX_IPC_FRAME_BYTES {
        return Err(format!("binary IPC frame out of bounds: {len}"));
    }
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload).map_err(|e| e.to_string())?;
    decode_postcard_payload::<IpcResponse>(&payload)
}

struct M2M3BenchResults {
    m2: DistStats,
    m2b: DistStats,
    m3_cold: DistStats,
    m3b_persistent: DistStats,
    m3c_push_wake: DistStats,
}

async fn bench_m2_and_m3(
    rt_dir: &Path,
) -> Result<M2M3BenchResults, Box<dyn std::error::Error>> {
    let t0_wall = now_wall_s();
    let writer = LedgerWriter::open_in_memory(t0_wall)?;
    let engine = CockpitEngine::new(writer, AdmissionPolicy::default());
    let daemon = DaemonHandle::spawn(engine)?;

    // M2: In-proc lock-free snapshot read (ArcSwap load, 64x batched against 24 MHz tick quantization)
    for _ in 0..64 {
        let _ = black_box(daemon.latest_snapshot_arc());
    }
    let mut m2_samples = Vec::with_capacity(2_000);
    for _ in 0..2_000 {
        let t0 = Instant::now();
        for _ in 0..64 {
            let snap = black_box(daemon.latest_snapshot_arc());
            black_box(snap.snapshot_seq);
        }
        let dt = t0.elapsed().as_nanos() as f64 / 64.0;
        m2_samples.push(dt);
    }

    // M2b: Actor dispatch(GetSnapshot)
    for _ in 0..10 {
        let _ = daemon
            .dispatch(IpcEnvelope {
                protocol_version: PROTOCOL_VERSION,
                idempotency_key: "warm".into(),
                caller: "bench".into(),
                request: IpcRequest::GetSnapshot,
            })
            .await;
    }
    let mut m2b_samples = Vec::with_capacity(200);
    for i in 0..200 {
        let t0 = Instant::now();
        let resp = daemon
            .dispatch(IpcEnvelope {
                protocol_version: PROTOCOL_VERSION,
                idempotency_key: format!("m2b-{i}"),
                caller: "bench".into(),
                request: IpcRequest::GetSnapshot,
            })
            .await;
        let dt = t0.elapsed().as_secs_f64() * 1_000_000.0;
        assert!(resp.ok);
        m2b_samples.push(dt);
    }

    // M3: Real UDS IPC binary postcard GetSnapshot round-trip (cold connect + persistent)
    let sock_path = rt_dir.join("bench.sock");
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let ipc_sock = sock_path.clone();
    let ipc_daemon = daemon.clone();
    let ipc_task = tokio::spawn(async move {
        let _ = serve_unix_ipc(&ipc_sock, ipc_daemon, shutdown_rx).await;
    });

    for _ in 0..200 {
        if sock_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let sock_cold = sock_path.clone();
    let (m3_samples, m3b_samples) = tokio::task::spawn_blocking(move || -> Result<(Vec<f64>, Vec<f64>), String> {
        let send_cold = |idx: usize| -> Result<f64, String> {
            let t0 = Instant::now();
            let mut stream = UnixStream::connect(&sock_cold).map_err(|e| e.to_string())?;
            let env = IpcEnvelope {
                protocol_version: PROTOCOL_VERSION,
                idempotency_key: format!("m3-{idx}"),
                caller: "bench".into(),
                request: IpcRequest::GetSnapshot,
            };
            let frame = encode_postcard_frame(&env)?;
            stream.write_all(&frame).map_err(|e| e.to_string())?;
            stream.flush().map_err(|e| e.to_string())?;
            let resp = read_binary_response(&mut stream)?;
            if !resp.ok {
                return Err("snapshot ipc failed".into());
            }
            Ok(t0.elapsed().as_secs_f64() * 1_000_000.0)
        };
        for w in 0..5 {
            let _ = send_cold(w)?;
        }
        let mut cold_out = Vec::with_capacity(80);
        for i in 0..80 {
            cold_out.push(send_cold(100 + i)?);
        }

        // Persistent binary UDS GetSnapshot over a single kept-open socket.
        let mut persist_stream = UnixStream::connect(&sock_cold).map_err(|e| e.to_string())?;
        let env = IpcEnvelope {
            protocol_version: PROTOCOL_VERSION,
            idempotency_key: "m3b-persist".into(),
            caller: "bench".into(),
            request: IpcRequest::GetSnapshot,
        };
        let req_frame = encode_postcard_frame(&env)?;
        for _ in 0..10 {
            persist_stream
                .write_all(&req_frame)
                .map_err(|e| e.to_string())?;
            persist_stream.flush().map_err(|e| e.to_string())?;
            let resp = read_binary_response(&mut persist_stream)?;
            if !resp.ok {
                return Err("persistent snapshot ipc failed".into());
            }
        }
        let mut persist_out = Vec::with_capacity(200);
        for _ in 0..200 {
            let t0 = Instant::now();
            persist_stream
                .write_all(&req_frame)
                .map_err(|e| e.to_string())?;
            persist_stream.flush().map_err(|e| e.to_string())?;
            let resp = read_binary_response(&mut persist_stream)?;
            if !resp.ok {
                return Err("persistent snapshot ipc failed".into());
            }
            persist_out.push(t0.elapsed().as_secs_f64() * 1_000_000.0);
        }
        Ok((cold_out, persist_out))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;

    // M3c: Persistent UDS Subscribe push wake latency (publish -> kernel wake -> client postcard decode)
    let (ts_tx, ts_rx) = std::sync::mpsc::channel::<Instant>();
    let (ack_tx, ack_rx) = tokio::sync::mpsc::channel::<()>(4);
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
    let sock_push = sock_path.clone();
    let sub_task = tokio::task::spawn_blocking(move || -> Result<Vec<f64>, String> {
        let mut stream = UnixStream::connect(&sock_push).map_err(|e| e.to_string())?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let sub_env = IpcEnvelope {
            protocol_version: PROTOCOL_VERSION,
            idempotency_key: "m3c-sub".into(),
            caller: "bench".into(),
            request: IpcRequest::Subscribe { since_seq: 0 },
        };
        let sub_frame = encode_postcard_frame(&sub_env)?;
        stream.write_all(&sub_frame).map_err(|e| e.to_string())?;
        stream.flush().map_err(|e| e.to_string())?;
        // Drain initial snapshot frame pushed immediately upon Subscribe.
        let init_resp = read_binary_response(&mut stream)?;
        if !init_resp.ok {
            let _ = ready_tx.send(Err("initial subscribe frame failed".into()));
            return Err("initial subscribe frame failed".into());
        }
        let _ = ready_tx.send(Ok(()));

        let mut push_samples = Vec::with_capacity(40);
        for round in 0..45usize {
            let resp = read_binary_response(&mut stream)?;
            let t1 = Instant::now();
            if !resp.ok {
                return Err("pushed frame not ok".into());
            }
            let t0 = ts_rx
                .recv_timeout(Duration::from_secs(2))
                .map_err(|e| e.to_string())?;
            if round >= 5 {
                push_samples.push(t1.saturating_duration_since(t0).as_secs_f64() * 1_000_000.0);
            }
            let _ = ack_tx.blocking_send(());
        }
        Ok(push_samples)
    });

    ready_rx
        .await
        .map_err(|_| "subscribe bench readiness dropped")?
        .map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;

    let mut ack_rx = ack_rx;
    for round in 0..45i64 {
        let doc = synthetic_doctor_report(t0_wall + 10 + round, true);
        let t0 = Instant::now();
        let _ = ts_tx.send(t0);
        daemon.update_doctor(doc).await;
        if tokio::time::timeout(Duration::from_secs(2), ack_rx.recv())
            .await
            .is_err()
        {
            return Err("timed out waiting for push ack".into());
        }
    }

    let m3c_samples = sub_task
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;

    let _ = shutdown_tx.send(true);
    let _ = ipc_task.await;

    Ok(M2M3BenchResults {
        m2: summarize(m2_samples),
        m2b: summarize(m2b_samples),
        m3_cold: summarize(m3_samples),
        m3b_persistent: summarize(m3b_samples),
        m3c_push_wake: summarize(m3c_samples),
    })
}

fn bench_m4_mmap_shm(rt_dir: &Path) -> Result<DistStats, Box<dyn std::error::Error>> {
    let shm_path = rt_dir.join("bench_status.shm");
    let t0_wall = now_wall_s();
    let mut engine = CockpitEngine::new(LedgerWriter::open_in_memory(t0_wall)?, AdmissionPolicy::default());
    let doc = synthetic_doctor_report(t0_wall, true);
    let snap = engine.capture_snapshot(t0_wall, true, doc)?;
    let writer = StatusShmWriter::open_or_create(&shm_path)?;
    writer.publish(&snap);

    let reader = StatusShmReader::open_ro(&shm_path)?;
    for _ in 0..64 {
        let copy = black_box(reader.read_consistent());
        assert!(copy.is_some());
    }

    let mut samples = Vec::with_capacity(2_000);
    for _ in 0..2_000 {
        let t0 = Instant::now();
        for _ in 0..64 {
            let copy = black_box(reader.read_consistent());
            if let Some(c) = copy {
                black_box(c.snapshot_seq);
            }
        }
        let dt_ns = t0.elapsed().as_nanos() as f64 / 64.0;
        samples.push(dt_ns);
    }
    drop(writer);
    Ok(summarize(samples))
}

fn bench_m5_sqlite_aged(rt_dir: &Path) -> Result<DistStats, Box<dyn std::error::Error>> {
    let db_path = rt_dir.join("aged_10k.db");
    let t0_wall = 1_797_000_000i64;
    let mut writer = LedgerWriter::open_file(&db_path, OpenMode::CreateOrOpen, t0_wall)?;

    // Seed deterministic aged rows inside a single transaction.
    writer.seed_aged_bench_data(t0_wall)?;
    writer.record_manual_balance(MilliCu(750_000), t0_wall + 20_000)?;
    let _ = writer.record_bench_receipt(
        &BenchReceipt {
            receipt_id: "rec-latest".into(),
            model_rev: "rev-head".into(),
            experiment: "aged-check".into(),
            kl_divergence: 0.001,
            ppl_delta_pct: 0.1,
            delta_nll: 0.01,
            tier4_passed: 22,
            tier4_total: 22,
        },
        t0_wall + 20_001,
    )?;

    let doc: DoctorReport = synthetic_doctor_report(t0_wall + 20_005, true);
    let conn = writer.raw_connection();
    for _ in 0..10 {
        let _ = read_snapshot_from_conn(
            conn,
            1,
            t0_wall + 20_005,
            true,
            doc.clone(),
            Instant::now(),
        )?;
    }
    let mut samples = Vec::with_capacity(150);
    for seq in 0..150u64 {
        let t0 = Instant::now();
        let snap = read_snapshot_from_conn(
            conn,
            seq,
            t0_wall + 20_005,
            true,
            doc.clone(),
            Instant::now(),
        )?;
        let dt = t0.elapsed().as_secs_f64() * 1_000_000.0;
        black_box(snap.snapshot_seq);
        samples.push(dt);
    }
    Ok(summarize(samples))
}

fn bench_m6_doctor() -> (f64, DistStats) {
    let t0 = Instant::now();
    let cold_doc = black_box(run_host_doctor());
    let cold_ms = t0.elapsed().as_secs_f64() * 1_000.0;
    black_box(cold_doc.checks.len());

    // Measure warm latency: 4 iters if subprocess-heavy (>50 ms), 50 iters if cached.
    let iters = if cold_ms > 50.0 { 4 } else { 50 };
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        let tw = Instant::now();
        let d = black_box(run_host_doctor());
        let dt = tw.elapsed().as_secs_f64() * 1_000.0;
        black_box(d.checks.len());
        samples.push(dt);
    }
    (cold_ms, summarize(samples))
}

fn spawn_mock_http_server(
    body: &'static str,
    stop: Arc<AtomicBool>,
) -> Result<(u16, std::thread::JoinHandle<()>), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;
    let handle = std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut sock, _)) => {
                    let _ = sock.set_nonblocking(false);
                    let _ = sock.set_read_timeout(Some(Duration::from_millis(500)));
                    let mut buf = [0u8; 2048];
                    loop {
                        match sock.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let req = &buf[..n];
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                                    body.len(),
                                    body
                                );
                                if sock.write_all(resp.as_bytes()).is_err() {
                                    break;
                                }
                                let _ = sock.flush();
                                if String::from_utf8_lossy(req)
                                    .to_ascii_lowercase()
                                    .contains("connection: close")
                                {
                                    break;
                                }
                            }
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(_) => break,
            }
        }
    });
    Ok((port, handle))
}

async fn bench_m7_local_probes() -> Result<(DistStats, DistStats), Box<dyn std::error::Error>> {
    let stop = Arc::new(AtomicBool::new(false));
    let (p1, h1) = spawn_mock_http_server(
        r#"{"data":[{"id":"qwen3-32b","x_mlx_pool":{"mode":"mlx","precision":"fp8","replicas":1,"context_window":32768}}]}"#,
        stop.clone(),
    )?;
    let (p2, h2) = spawn_mock_http_server(r#"{"status":"healthy","db":"ok"}"#, stop.clone())?;
    let (p3, h3) = spawn_mock_http_server("Prometheus Server is Ready.\n", stop.clone())?;
    let (p4, h4) = spawn_mock_http_server(r#"{"ok":true,"protocol_version":1}"#, stop.clone())?;

    let client = GcpHttpClient::shared();
    let urls = [
        format!("http://127.0.0.1:{p1}/v1/models"),
        format!("http://127.0.0.1:{p2}/health/readiness"),
        format!("http://127.0.0.1:{p3}/-/ready"),
        format!("http://127.0.0.1:{p4}/health"),
    ];
    let url_refs = [
        urls[0].as_str(),
        urls[1].as_str(),
        urls[2].as_str(),
        urls[3].as_str(),
    ];

    // Warmup keep-alive HTTP pool
    for _ in 0..5 {
        let _ = client.probe_four_urls_concurrent(url_refs).await;
    }

    let mut warm_samples = Vec::with_capacity(60);
    for _ in 0..60 {
        let t0 = Instant::now();
        let res = client.probe_four_urls_concurrent(url_refs).await;
        let dt = t0.elapsed().as_secs_f64() * 1_000.0;
        assert!(res.iter().all(|r| matches!(r, Ok(200))));
        warm_samples.push(dt);
    }

    // Grab 4 unbound ephemeral ports that immediately refuse connection.
    let closed_ports: Vec<u16> = (0..4)
        .filter_map(|_| {
            TcpListener::bind("127.0.0.1:0")
                .ok()
                .and_then(|l| l.local_addr().ok())
                .map(|a| a.port())
        })
        .collect();
    let closed_urls = [
        format!("http://127.0.0.1:{}/health", closed_ports[0]),
        format!("http://127.0.0.1:{}/health", closed_ports[1]),
        format!("http://127.0.0.1:{}/health", closed_ports[2]),
        format!("http://127.0.0.1:{}/health", closed_ports[3]),
    ];
    let closed_refs = [
        closed_urls[0].as_str(),
        closed_urls[1].as_str(),
        closed_urls[2].as_str(),
        closed_urls[3].as_str(),
    ];
    let mut off_samples = Vec::with_capacity(20);
    for _ in 0..20 {
        let t0 = Instant::now();
        let _ = client.probe_four_urls_concurrent(closed_refs).await;
        off_samples.push(t0.elapsed().as_secs_f64() * 1_000.0);
    }

    stop.store(true, Ordering::Relaxed);
    let _ = h1.join();
    let _ = h2.join();
    let _ = h3.join();
    let _ = h4.join();

    Ok((summarize(warm_samples), summarize(off_samples)))
}

struct BenchMockColabProvider;

impl AsyncColabProvider for BenchMockColabProvider {
    fn dispatch_effect<'a>(
        &'a self,
        _snapshot: &'a CockpitSnapshot,
        _lease_id: &'a str,
        effect_kind: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<ProviderDispatchResult, String>> + Send + 'a>> {
        let kind = effect_kind.to_string();
        Box::pin(async move {
            if matches!(kind.as_str(), "UNASSIGN_RUNTIME" | "EMERGENCY_KILL" | "RECONCILE_RUNTIME") {
                Ok(ProviderDispatchResult::ReleasedConfirmed {
                    wall_s: now_wall_s(),
                })
            } else {
                Ok(ProviderDispatchResult::Dispatched {
                    note: format!("{kind} handled"),
                })
            }
        })
    }

    fn probe_usage<'a>(
        &'a self,
        _snapshot: &'a CockpitSnapshot,
    ) -> Pin<Box<dyn Future<Output = Result<ColabUsageReading, String>> + Send + 'a>> {
        Box::pin(async move {
            Ok(ColabUsageReading {
                balance_mcu: MilliCu(744_000),
                rate_mcu_h: MilliCu::ZERO,
                active_assignments: 0,
            })
        })
    }
}

async fn bench_m8_stop_outbox() -> Result<f64, Box<dyn std::error::Error>> {
    let t0_wall = now_wall_s() - 100;
    let mut writer = LedgerWriter::open_in_memory(t0_wall)?;
    for n in 1..=12 {
        writer.record_gate(
            &format!("G{n}"),
            GateStatus::Pass,
            if n <= 3 { Some(960) } else { None },
            "ok",
            "bench",
            t0_wall,
        )?;
    }
    writer.record_balance_refresh(MilliCu(750_000), t0_wall, 30)?;
    let (lease_id, _) = writer.admit_lease(
        &AdmissionPolicy::default(),
        "k-bench-kill",
        "lease-bench-kill",
        "TPSExperiments",
        ultra_domain::Accelerator::G4Blackwell,
        ultra_domain::Seconds(3_600),
        None,
        "bench kill",
        None,
        t0_wall + 1,
    )?;
    let lease_id = lease_id.ok_or("expected bench lease admitted")?;
    writer.transition_lease(&lease_id, ultra_domain::LeaseState::Starting, t0_wall + 2, "start")?;
    writer.transition_lease(&lease_id, ultra_domain::LeaseState::Active, t0_wall + 3, "active")?;

    let engine = CockpitEngine::new(writer, AdmissionPolicy::default());
    let daemon = DaemonHandle::spawn_simulation(engine)?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let mut snap_rx = daemon.subscribe_snapshots();

    let worker = tokio::spawn(run_outbox_worker_with_provider(
        daemon.clone(),
        Arc::new(BenchMockColabProvider),
        shutdown_rx,
    ));
    // Let worker process initial START_RUNTIME item so queue is idle before stop arrives.
    tokio::time::sleep(Duration::from_millis(20)).await;

    let t0 = Instant::now();
    let resp = daemon
        .dispatch(IpcEnvelope {
            protocol_version: PROTOCOL_VERSION,
            idempotency_key: "m8-bench-stop".into(),
            caller: "bench".into(),
            request: IpcRequest::RequestStop {
                lease_id: Some("lease-bench-kill".into()),
                reason: "m8 benchmark".into(),
            },
        })
        .await;
    assert!(resp.ok);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let dispatched = {
            let snap = snap_rx.borrow();
            snap.active_leases
                .iter()
                .find(|l| l.lease_id == "lease-bench-kill")
                .is_some_and(|l| {
                    matches!(
                        l.state,
                        ultra_domain::LeaseState::ReleaseConfirmed
                            | ultra_domain::LeaseState::Settling
                            | ultra_domain::LeaseState::Released
                    )
                })
        };
        if dispatched {
            break;
        }
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            break;
        }
        let _ = tokio::time::timeout(rem, snap_rx.changed()).await;
    }
    let dt_ms = t0.elapsed().as_secs_f64() * 1_000.0;

    let _ = shutdown_tx.send(true);
    let _ = worker.await;
    Ok(dt_ms)
}

/// Times of one stop, in milliseconds.
struct StopDispatch {
    durable_commit: f64,
    first_outbound: f64,
    provider_response: f64,
}

/// One calibrated account with an active lease, then one stop through the real stop worker.
async fn stop_through_simulator(dir: &Path) -> Result<StopDispatch, Box<dyn std::error::Error>> {
    const PROFILE: &str = "per";
    const HARDWARE: &str = "VARIANT_GPU/L4/SHAPE_STANDARD";

    let sim = Simulator::start().await?;
    sim.set_usage(742.5, 0.0, 0);
    let keychain = Arc::new(MockKeychainReader::default());
    keychain.insert(
        "google-colab-cli",
        "oauth_token",
        simulator::oauth_credential_json(),
    );
    std::fs::create_dir_all(dir)?;
    let db = dir.join("cockpit.db");
    let open = || {
        LedgerWriter::open_file_with_kind(
            &db,
            OpenMode::CreateOrOpen,
            LedgerKind::Simulation,
            now_wall_s(),
        )
    };
    let spawn = |writer: LedgerWriter| -> Result<DaemonHandle, Box<dyn std::error::Error>> {
        let provider = Arc::new(ProviderRuntime::new(sim.config(), keychain.clone())?);
        Ok(DaemonHandle::spawn_runtime(
            CockpitEngine::new(writer, AdmissionPolicy::default()),
            RuntimeServices {
                clock: Arc::new(HostMacClock),
                provider: Some(provider),
            },
            None,
        )?)
    };

    let mut writer = open()?;
    let mut account = writer
        .list_accounts()?
        .into_iter()
        .find(|a| a.profile_id == PROFILE)
        .ok_or("no per account")?;
    account.gcp_project_id = Some(simulator::QUOTA_PROJECT.into());
    writer.upsert_account(&account, now_wall_s())?;
    let daemon = spawn(writer)?;
    observe_profile(&daemon, PROFILE).await?;
    daemon.shutdown().await;

    // A measured L4 rate and current G1 and G11 evidence, which calibration C1 would give.
    let mut writer = open()?;
    let now = now_wall_s();
    let subject = writer
        .list_accounts()?
        .into_iter()
        .find(|a| a.profile_id == PROFILE)
        .and_then(|a| a.verified_subject_id)
        .ok_or("the account has no verified subject")?;
    writer.upsert_hardware_catalog(
        &HardwareCatalogEntry::new(
            HardwareSpecKey::from_accelerator(Accelerator::L4Ada),
            true,
            Some((MilliCu(2_977), now)),
            Some(23_034),
        ),
        now,
    )?;
    for gate_id in ["G1", "G11"] {
        writer.record_gate_evidence_v6(&GateEvidenceRecord {
            profile_id: PROFILE,
            gate_id,
            status: GateStatus::Pass,
            tail_s_unlocked: None,
            evidence_summary: "seeded",
            detail: "bench",
            verified_wall_s: now,
            verified_subject_id: &subject,
            hardware_key: Some(HARDWARE),
            image_version: None,
            policy_rev: GATE_POLICY_REV,
            expires_wall_s: Some(now + 86_400),
            evidence_hash: "seeded",
            source: TrustedGateSource::DaemonInternal,
        })?;
    }
    let daemon = spawn(writer)?;

    let send = |request: PublicIpcRequest| -> Result<_, Box<dyn std::error::Error>> {
        let proof = HumanAuthProof {
            policy_nonce: format!("bench-{}", now_wall_s()),
            canonical_request_sha256: request.canonical_request_hash()?,
            authenticated_wall_s: now_wall_s(),
            biometry_or_passcode: "bench".into(),
        };
        let envelope = PublicIpcEnvelope {
            protocol_version: PROTOCOL_VERSION_V4,
            idempotency_key: format!("bench-{}", proof.canonical_request_sha256),
            caller: "bench".into(),
            human_auth: Some(proof),
            request,
        };
        let daemon = daemon.clone();
        Ok(async move { daemon.dispatch_v4(envelope).await })
    };

    let approval = send(PublicIpcRequest::ApproveRuntime(RuntimeApprovalRequest {
        profile_id: PROFILE.into(),
        owner_id: "ultra-cockpit".into(),
        hardware_key: HARDWARE.into(),
        workload: WorkloadProfile::InteractiveCompute,
        sleep_policy: SleepPolicy::StopOnSleep,
        max_ttl_s: Seconds(3_600),
        max_reservation_mcu: MilliCu(30_000),
        expires_wall_s: now_wall_s() + 3_600,
    }))?
    .await;
    let PublicIpcPayload::ApprovalIssued(approval) = approval.payload else {
        return Err(format!("no approval: {:?}", approval.payload).into());
    };
    let admitted = send(PublicIpcRequest::RequestRuntime(RuntimeLeaseRequest {
        profile_id: PROFILE.into(),
        owner_id: "ultra-cockpit".into(),
        hardware_key: HARDWARE.into(),
        workload: WorkloadProfile::InteractiveCompute,
        sleep_policy: SleepPolicy::StopOnSleep,
        ttl_s: Seconds(3_600),
        tail_s: None,
        job_label: "bench".into(),
        approval_id: Some(approval.approval_id),
        replacing_lease_id: None,
    }))?
    .await;
    let PublicIpcPayload::RuntimeAdmitted { lease_id, .. } = admitted.payload else {
        return Err(format!("not admitted: {:?}", admitted.payload).into());
    };
    let state = |daemon: &DaemonHandle| {
        daemon
            .latest_snapshot_arc()
            .runtime_leases
            .iter()
            .find(|l| l.lease_id == lease_id)
            .map(|l| l.state)
    };
    Orchestrator::new(daemon.clone()).step().await;
    if state(&daemon) != Some(LeaseState::Active) {
        return Err(format!("the lease did not start: {:?}", state(&daemon)).into());
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let worker = StopWorker::new(daemon.clone())?.ok_or("provider access is off")?;
    let worker = tokio::spawn(run_stop_worker(worker, shutdown_rx));
    // The worker is idle before the stop arrives, as in the running daemon.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let mut published = daemon.subscribe_seq();
    let request = send(PublicIpcRequest::StopSelected {
        lease_ids: vec![lease_id.clone()],
        reason: "m8 http benchmark".into(),
    })?;

    let start = Instant::now();
    let response = request.await;
    let durable_commit = start.elapsed();
    if !response.ok {
        return Err(format!("the stop was refused: {:?}", response.payload).into());
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        while state(&daemon) != Some(LeaseState::Settling) {
            if published.changed().await.is_err() {
                break;
            }
        }
    })
    .await?;
    let provider_response = start.elapsed();
    let delete = sim
        .requests_for(Route::DeleteRuntime)
        .into_iter()
        .next()
        .ok_or("no delete request reached the simulator")?;
    let first_outbound = delete.received_at.saturating_duration_since(start);

    let _ = shutdown_tx.send(true);
    let _ = worker.await;
    daemon.shutdown().await;
    let ms = |d: Duration| d.as_secs_f64() * 1_000.0;
    Ok(StopDispatch {
        durable_commit: ms(durable_commit),
        first_outbound: ms(first_outbound),
        provider_response: ms(provider_response),
    })
}

async fn bench_m8_http_dispatch(
    rt_dir: &Path,
) -> Result<HttpDispatchBenchReport, Box<dyn std::error::Error>> {
    const ITERS: usize = 15;
    let mut runs = Vec::with_capacity(ITERS);
    for run in 0..ITERS {
        runs.push(stop_through_simulator(&rt_dir.join(format!("m8-{run}"))).await?);
    }
    let median = |value: fn(&StopDispatch) -> f64| summarize(runs.iter().map(value).collect()).p50;
    Ok(HttpDispatchBenchReport {
        iters: ITERS,
        durable_commit_ms: median(|r| r.durable_commit),
        first_outbound_bytes_ms: median(|r| r.first_outbound),
        provider_response_ms: median(|r| r.provider_response),
    })
}

async fn bench_m9_settlement_unlock() -> Result<f64, Box<dyn std::error::Error>> {
    // Avoid racing across an integer-second boundary during setup.
    if let Ok(d) = SystemTime::now().duration_since(UNIX_EPOCH)
        && d.subsec_millis() > 750
    {
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    let now = now_wall_s();
    let mut writer = LedgerWriter::open_in_memory(now - 2_000)?;
    for n in 1..=12 {
        writer.record_gate(
            &format!("G{n}"),
            GateStatus::Pass,
            if n <= 3 { Some(960) } else { None },
            "ok",
            "bench",
            now - 2_000,
        )?;
    }
    writer.record_balance_refresh(MilliCu(750_000), now - 1_500, 30)?;
    let (lease_id, _) = writer.admit_lease(
        &AdmissionPolicy::default(),
        "k-bench-settle",
        "lease-bench-settle",
        "TPSExperiments",
        ultra_domain::Accelerator::G4Blackwell,
        ultra_domain::Seconds(600),
        None,
        "bench settle",
        None,
        now - 1_400,
    )?;
    let lease_id = lease_id.ok_or("expected bench settle lease")?;
    writer.transition_lease(&lease_id, ultra_domain::LeaseState::Starting, now - 1_350, "start")?;
    writer.transition_lease(&lease_id, ultra_domain::LeaseState::Active, now - 1_300, "active")?;

    let daemon = DaemonHandle::spawn_simulation(CockpitEngine::new(writer, AdmissionPolicy::default()))?;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let mut snap_rx = daemon.subscribe_snapshots();
    let watcher = tokio::spawn(run_settlement_watcher_with_provider(
        daemon.clone(),
        Arc::new(BenchMockColabProvider),
        shutdown_rx,
    ));

    // Confirm release at now - 1199 -> real 1,200 s cooldown expires at now + 1.
    let rel_wall = now - 1_199;
    let ready_at_s = rel_wall + 1_200;
    let deadline_sys = UNIX_EPOCH + Duration::from_secs(ready_at_s as u64);

    let resp = daemon.confirm_release_internal(&lease_id, rel_wall).await;
    assert!(resp.ok);

    let timeout_at = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        if snap_rx.borrow().active_leases.is_empty() {
            break;
        }
        let rem = timeout_at.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            break;
        }
        let _ = tokio::time::timeout(rem, snap_rx.changed()).await;
    }
    let lag_ms = SystemTime::now()
        .duration_since(deadline_sys)
        .map(|d| d.as_secs_f64() * 1_000.0)
        .unwrap_or(0.0);

    let _ = shutdown_tx.send(true);
    let _ = watcher.await;
    Ok(lag_ms)
}

async fn run_one_cloud_sync(cfg: &CollectorConfig, measure_live_bq_probe: bool) -> CloudStageReport {
    let wall_t0 = Instant::now();

    let project = resolve_gcp_project(cfg).await;
    let explicit_tbl = cfg.bq_billing_table.as_deref();

    // True parallel DAG from t=0: warm OAuth2 token concurrently with agy & local probes.
    let (
        (gcp_project_ms, bq_table, bq_discover_ms, bq_ms, billing, colab_ms, colab, meta_ms),
        (agy_quota_ms, agy),
        (local_probes_ms, svcs),
    ) = tokio::join!(
        async {
            let t_tok = Instant::now();
            let _ = GcpHttpClient::shared().warm_token(&project).await;
            let tok_ms = t_tok.elapsed().as_secs_f64() * 1_000.0;

            let ((bq_table, bq_discover_ms, bq_ms, billing), (colab_ms, colab_tuple), (meta_ms, _meta)) =
                tokio::join!(
                    async {
                        let td = Instant::now();
                        let tbl = discover_bq_billing_table(&project, explicit_tbl).await;
                        let d_ms = td.elapsed().as_secs_f64() * 1_000.0;
                        let tb = Instant::now();
                        let b = collect_gcp_billing(&project, &tbl).await;
                        (tbl, d_ms, tb.elapsed().as_secs_f64() * 1_000.0, b)
                    },
                    async {
                        let tc = Instant::now();
                        let c = collect_colab_api_status(&project).await;
                        (tc.elapsed().as_secs_f64() * 1_000.0, c)
                    },
                    async {
                        let tm = Instant::now();
                        let m = GcpHttpClient::shared()
                            .collect_service_metadata(&project)
                            .await;
                        (tm.elapsed().as_secs_f64() * 1_000.0, m)
                    }
                );
            (
                tok_ms,
                bq_table,
                bq_discover_ms,
                bq_ms,
                billing,
                colab_ms,
                colab_tuple,
                meta_ms,
            )
        },
        async {
            let ta = Instant::now();
            let a = collect_agy_quota().await;
            (ta.elapsed().as_secs_f64() * 1_000.0, a)
        },
        async {
            let tl = Instant::now();
            let s = collect_local_services().await;
            (tl.elapsed().as_secs_f64() * 1_000.0, s)
        },
    );

    let total_wall_ms = wall_t0.elapsed().as_secs_f64() * 1_000.0;
    let gcp_rest_only_ms = gcp_project_ms + (bq_discover_ms + bq_ms).max(meta_ms);
    let local_up_count = svcs.iter().filter(|s| s.ok).count();

    let gcp_billing_live_rest_ms = if measure_live_bq_probe {
        let t_live = Instant::now();
        let _ = GcpHttpClient::shared()
            .collect_gcp_billing_live(&project, &bq_table)
            .await;
        Some(t_live.elapsed().as_secs_f64() * 1_000.0)
    } else {
        None
    };

    CloudStageReport {
        gcp_project_ms,
        bq_discover_ms,
        local_probes_ms,
        agy_quota_ms,
        gcp_billing_ms: bq_ms,
        gcp_billing_live_rest_ms,
        colab_api_ms: colab_ms,
        gcp_rest_or_cli_ms: gcp_rest_only_ms,
        total_wall_ms,
        agy_ok: agy.ok,
        bq_ok: billing.error.is_none(),
        colab_ok: colab.colaboratory_enabled,
        local_up_count,
    }
}

fn parse_args() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--live-cloud" {
            map.insert("live_cloud".into(), "1".into());
        } else if let Some(val) = arg.strip_prefix("--")
            && let Some(next) = args.next()
        {
            map.insert(val.to_string(), next);
        }
    }
    map
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args();
    let wave = args
        .get("wave")
        .cloned()
        .unwrap_or_else(|| "wave_0_baseline".into());
    let out_path = args.get("out").map(PathBuf::from);
    let live_cloud = args.contains_key("live_cloud");

    let rt_dir = TempDirGuard::new(&wave)?;

    eprintln!("[ultra-bench] Running wave={wave} (live_cloud={live_cloud})...");

    let m1 = bench_m1_clock();
    eprintln!("  M1 clock_sample_ns          p50={:.1} ns", m1.p50);

    let m2m3 = bench_m2_and_m3(rt_dir.path()).await?;
    eprintln!(
        "  M2 snapshot_read_inproc_ns  p50={:.1} ns | M2b actor_get_snapshot_us p50={:.2} us",
        m2m3.m2.p50, m2m3.m2b.p50
    );
    eprintln!(
        "  M3 uds_snapshot_rtt_us      cold p50={:.1} us | persist p50={:.1} us | push p50={:.1} us",
        m2m3.m3_cold.p50, m2m3.m3b_persistent.p50, m2m3.m3c_push_wake.p50
    );

    let m4 = bench_m4_mmap_shm(rt_dir.path())?;
    eprintln!("  M4 mmap_shm_read_ns         p50={:.1} ns", m4.p50);

    let m5 = bench_m5_sqlite_aged(rt_dir.path())?;
    eprintln!("  M5 sqlite_snapshot_10k_us   p50={:.1} us", m5.p50);

    let (m6_cold, m6_warm) = bench_m6_doctor();
    eprintln!(
        "  M6 host_doctor_ms           cold={:.2} ms | warm p50={:.2} ms",
        m6_cold, m6_warm.p50
    );

    let (m7_warm, m7_off) = bench_m7_local_probes().await?;
    eprintln!(
        "  M7 local_service_probes_ms  warm p50={:.3} ms | offline p50={:.3} ms",
        m7_warm.p50, m7_off.p50
    );

    let m8 = bench_m8_stop_outbox().await?;
    eprintln!("  M8 stop_simulation_ms       {:.2} ms", m8);
    let m8_http = bench_m8_http_dispatch(rt_dir.path()).await?;
    eprintln!(
        "  M8 http_dispatch            commit p50={:.2} ms | first bytes p50={:.2} ms | removal recorded p50={:.2} ms",
        m8_http.durable_commit_ms, m8_http.first_outbound_bytes_ms, m8_http.provider_response_ms
    );

    let m9_lag = bench_m9_settlement_unlock().await?;
    eprintln!("  M9 settlement_unlock_lag_ms {:.2} ms", m9_lag);
    let (m9_implemented, m9_lag_ms) = (true, Some(m9_lag));

    let (m10_cold, m10_warm) = if live_cloud {
        let cfg = CollectorConfig::from_env();
        let cold = run_one_cloud_sync(&cfg, false).await;
        eprintln!(
            "  M10 cloud_sync (cold)       total={:.1} ms (tok={:.0}, discover={:.0}, agy={:.0}, bq={:.0}, colab={:.0})",
            cold.total_wall_ms,
            cold.gcp_project_ms,
            cold.bq_discover_ms,
            cold.agy_quota_ms,
            cold.gcp_billing_ms,
            cold.colab_api_ms
        );
        let warm = run_one_cloud_sync(&cfg, true).await;
        eprintln!(
            "  M10 cloud_sync (warm)       total={:.2} ms (gcp={:.2} ms, live_bq_rtt={:.1} ms, agy={:.2} ms)",
            warm.total_wall_ms,
            warm.gcp_rest_or_cli_ms,
            warm.gcp_billing_live_rest_ms.unwrap_or(0.0),
            warm.agy_quota_ms
        );
        (Some(cold), Some(warm))
    } else {
        (None, None)
    };

    let report = BenchReport {
        wave,
        timestamp_unix_s: now_wall_s(),
        m1_clock_sample_ns: m1,
        m2_snapshot_read_inproc_ns: m2m3.m2,
        m2b_actor_get_snapshot_us: m2m3.m2b,
        m3_uds_snapshot_rtt_us: m2m3.m3_cold,
        m3b_uds_persistent_rtt_us: Some(m2m3.m3b_persistent),
        m3c_uds_push_wake_us: Some(m2m3.m3c_push_wake),
        m4_mmap_shm_read_ns: Some(m4),
        m5_sqlite_snapshot_10k_us: m5,
        m6_host_doctor_cold_ms: m6_cold,
        m6b_host_doctor_warm_ms: m6_warm,
        m7_local_service_probes_ms: m7_warm,
        m7b_local_service_offline_ms: m7_off,
        m8_stop_outbox_dispatch_ms: Some(m8),
        m8_stop_simulation_ms: Some(m8),
        m8_http_dispatch: Some(m8_http),
        m9_settlement_unlock_lag_ms: m9_lag_ms,
        m9_implemented,
        m10_cloud_cold: m10_cold,
        m10_cloud_warm: m10_warm,
    };

    let json = serde_json::to_string_pretty(&report)?;
    if let Some(path) = out_path {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, &json)?;
        eprintln!("[ultra-bench] Wrote report to {}", path.display());
    } else {
        println!("{json}");
    }
    Ok(())
}
