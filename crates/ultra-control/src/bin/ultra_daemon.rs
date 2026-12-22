use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{Level, info, warn};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};
use ultra_control::colab::run_ledger_settlement_watcher;
use ultra_control::collectors::{CollectorConfig, run_telemetry_loop};
use ultra_control::ipc::serve_unix_ipc;
use ultra_control::lock::LedgerLock;
use ultra_control::orchestrator::{ProviderRuntime, run_orchestrator_loop};
#[cfg(target_os = "macos")]
use ultra_control::power::{MacOsPowerBackend, PowerActionHandler, PowerMonitor};
use ultra_control::pwa::{HttpControlState, live_router, mcp_router, pwa_router};
use ultra_control::reaper::run_reaper_loop;
use ultra_control::runtime::{DaemonHandle, RuntimeServices};
use ultra_control::shutdown::{DaemonTasks, drain_and_close};
use ultra_control::stop_worker::{StopWorker, run_stop_worker};
use ultra_control::{default_db_path, default_shm_path, default_socket_path};
#[cfg(target_os = "macos")]
use ultra_domain::SleepPolicy;
use ultra_domain::{AdmissionPolicy, LeaseState};
use ultra_engine::{CockpitEngine, HostMacClock, read_host_clock};
use ultra_store::{LedgerWriter, OpenMode};

/// Process exit code after a shutdown signal. `SIGTERM` while a lease is not released is a
/// failure (1). All other shutdowns are clean (0).
fn exit_code_for_shutdown(sigterm_received: bool, has_nonterminal_leases: bool) -> i32 {
    i32::from(sigterm_received && has_nonterminal_leases)
}

/// Log directives that hold even when `RUST_LOG` is set. `tungstenite` logs a WebSocket URL at
/// its debug and trace levels, and a runtime proxy URL carries the proxy token.
const TOKEN_SAFE_DIRECTIVES: [&str; 2] = ["tungstenite=warn", "tokio_tungstenite=warn"];

fn log_filter(rust_log: Option<&str>) -> EnvFilter {
    let mut filter = rust_log
        .and_then(|text| EnvFilter::try_new(text).ok())
        .unwrap_or_else(|| EnvFilter::new("info"));
    for directive in TOKEN_SAFE_DIRECTIVES {
        if let Ok(directive) = directive.parse() {
            filter = filter.add_directive(directive);
        }
    }
    filter
}

/// False for a WebSocket library event below `WARN`. A more specific `RUST_LOG` directive, such
/// as `tungstenite::handshake=trace`, would win over [`TOKEN_SAFE_DIRECTIVES`]; this rule has no
/// override.
fn may_log(target: &str, level: Level) -> bool {
    let websocket = target.starts_with("tungstenite") || target.starts_with("tokio_tungstenite");
    !websocket || level <= Level::WARN
}

/// The provider clients, or `None`. With collectors off the daemon never reads a credential.
fn provider_runtime(collectors: &CollectorConfig) -> Option<Arc<ProviderRuntime>> {
    if collectors.disabled {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        ProviderRuntime::production()
            .inspect_err(|error| warn!(%error, "runtime control is off"))
            .ok()
            .map(Arc::new)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
fn is_power_active_state(state: LeaseState) -> bool {
    matches!(
        state,
        LeaseState::Reserved
            | LeaseState::Starting
            | LeaseState::Active
            | LeaseState::Unknown
            | LeaseState::StopRequested
    )
}

#[cfg(target_os = "macos")]
struct DaemonPowerHandler {
    daemon: DaemonHandle,
    rt: tokio::runtime::Handle,
}

#[cfg(target_os = "macos")]
fn is_gce_power_active_state(state: ultra_domain::GceLeaseState) -> bool {
    matches!(
        state,
        ultra_domain::GceLeaseState::Reserved
            | ultra_domain::GceLeaseState::Starting
            | ultra_domain::GceLeaseState::Running
            | ultra_domain::GceLeaseState::Unknown
            | ultra_domain::GceLeaseState::StopRequested
    )
}

#[cfg(target_os = "macos")]
impl PowerActionHandler for DaemonPowerHandler {
    fn active_leases(&self) -> Vec<(String, SleepPolicy)> {
        let mut out: Vec<(String, SleepPolicy)> = self
            .daemon
            .latest_snapshot_arc()
            .runtime_leases
            .iter()
            .filter(|lease| is_power_active_state(lease.state))
            .map(|lease| (lease.lease_id.clone(), lease.sleep_policy))
            .collect();
        if let Ok(gce) = self.rt.block_on(self.daemon.gce_leases()) {
            for g in gce {
                if is_gce_power_active_state(g.state) {
                    out.push((g.lease_id, g.sleep_policy));
                }
            }
        }
        out
    }

    fn stop_leases(&self, lease_ids: &[String]) {
        if lease_ids.is_empty() {
            return;
        }
        let (gce_ids, colab_ids): (Vec<String>, Vec<String>) = lease_ids
            .iter()
            .cloned()
            .partition(|id| id.starts_with("gce-"));
        if !colab_ids.is_empty()
            && let Err(error) = self
                .rt
                .block_on(self.daemon.request_power_sleep_stop(colab_ids))
        {
            warn!(%error, "power sleep policy stop request failed");
        }
        if !gce_ids.is_empty()
            && let Err(error) = self
                .rt
                .block_on(self.daemon.request_gce_power_sleep_stop(gce_ids))
        {
            warn!(%error, "GCE power sleep policy stop request failed");
        }
    }

    fn reconcile_on_wake(&self) {
        let daemon = self.daemon.clone();
        self.rt.spawn(async move {
            let _ = daemon.trigger_clock_tick().await;
            daemon.orchestrator_notifier().notify_one();
            daemon.gce_notifier().notify_one();
            daemon.trigger_sync();
        });
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rust_log = std::env::var("RUST_LOG").ok();
    tracing_subscriber::registry()
        .with(log_filter(rust_log.as_deref()))
        .with(tracing_subscriber::filter::filter_fn(|meta| {
            may_log(meta.target(), *meta.level())
        }))
        .with(tracing_subscriber::fmt::layer().with_target(false).boxed())
        .init();

    let db_path = std::env::var_os("ULTRA_DB_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(default_db_path);
    let sock_path = std::env::var_os("ULTRA_SOCKET_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(default_socket_path);
    let shm_path = std::env::var_os("ULTRA_SHM_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(default_shm_path);
    let kill_token = std::env::var("ULTRA_OPERATOR_KILL_TOKEN")
        .unwrap_or_else(|_| uuid::Uuid::new_v4().to_string());

    // Lock first: a second daemon must not touch the ledger, the status SHM or the live socket.
    let _ledger_lock = LedgerLock::acquire_for_db(&db_path)?;
    // Install the handler before the socket exists. Until then, SIGTERM ends the process at once.
    let mut sigterm = signal(SignalKind::terminate())?;

    let now = read_host_clock();
    let writer = LedgerWriter::open_file(&db_path, OpenMode::CreateOrOpen, now.wall_s)?;
    let engine = CockpitEngine::new(writer, AdmissionPolicy::default());
    let collector_cfg = CollectorConfig::from_env();
    let services = RuntimeServices {
        clock: Arc::new(HostMacClock),
        provider: provider_runtime(&collector_cfg),
    };
    let daemon = DaemonHandle::spawn_runtime(engine, services, Some(&shm_path))?;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let http_state = HttpControlState::new(daemon.clone(), kill_token);

    // Strict 127.0.0.1 loopback-only listeners (NEVER 0.0.0.0!)
    let mut listeners: Vec<JoinHandle<()>> = Vec::new();
    let bind_http = std::env::var("ULTRA_BIND_HTTP").unwrap_or_else(|_| "1".into()) == "1";
    if bind_http {
        let s4010 = http_state.clone();
        let s4011 = http_state.clone();
        let s4012 = http_state.clone();
        listeners.push(tokio::spawn(async move {
            let addr = SocketAddr::from(([127, 0, 0, 1], 4010));
            if let Ok(l) = tokio::net::TcpListener::bind(addr).await {
                info!("live token control surface bound strictly to {addr}");
                let _ = axum::serve(l, live_router(s4010)).await;
            } else {
                warn!("port 127.0.0.1:4010 unavailable");
            }
        }));
        listeners.push(tokio::spawn(async move {
            let addr = SocketAddr::from(([127, 0, 0, 1], 4011));
            if let Ok(l) = tokio::net::TcpListener::bind(addr).await {
                info!("MCP policy proxy bound strictly to {addr}");
                let _ = axum::serve(l, mcp_router(s4011)).await;
            } else {
                warn!("port 127.0.0.1:4011 unavailable");
            }
        }));
        listeners.push(tokio::spawn(async move {
            let addr = SocketAddr::from(([127, 0, 0, 1], 4012));
            if let Ok(l) = tokio::net::TcpListener::bind(addr).await {
                info!("iPad PWA surface bound strictly to {addr} (Tailscale Serve maps :8443)");
                let _ = axum::serve(l, pwa_router(s4012)).await;
            } else {
                warn!("port 127.0.0.1:4012 unavailable");
            }
        }));
    }

    let reaper_handle = tokio::spawn(run_reaper_loop(daemon.clone(), shutdown_rx.clone()));
    // These act only on v4 leases, and they read a credential only when such a lease needs it.
    // The stop worker also resumes every stop that was in flight when the daemon last ended.
    let mut runtime_handles: Vec<JoinHandle<()>> = Vec::new();
    if let Some(worker) = StopWorker::new(daemon.clone())? {
        runtime_handles.push(tokio::spawn(run_stop_worker(worker, shutdown_rx.clone())));
        runtime_handles.push(tokio::spawn(run_orchestrator_loop(
            daemon.clone(),
            shutdown_rx.clone(),
        )));
        runtime_handles.push(tokio::spawn(run_ledger_settlement_watcher(
            daemon.clone(),
            shutdown_rx.clone(),
        )));
    }
    if !collector_cfg.disabled {
        match (
            ultra_provider::HttpGceClient::production(),
            ultra_provider::HttpGceClient::production(),
        ) {
            (Ok(orch_client), Ok(stop_client)) => {
                let auth = Arc::new(ultra_control::gce_worker::ProductionGceAuth);
                let shared = Arc::new(ultra_control::gce_worker::SharedGceState::default());
                struct GceWorkerExitGuard(DaemonHandle);
                impl Drop for GceWorkerExitGuard {
                    fn drop(&mut self) {
                        self.0.clear_gce_workers_ready();
                    }
                }
                daemon.mark_gce_workers_ready();
                let orch_daemon = daemon.clone();
                let orch_shutdown = shutdown_rx.clone();
                let orch_auth = auth.clone();
                let orch_shared = shared.clone();
                runtime_handles.push(tokio::spawn(async move {
                    let _exit_guard = GceWorkerExitGuard(orch_daemon.clone());
                    ultra_control::gce_worker::run_gce_orchestrator(
                        orch_daemon,
                        ultra_control::gce_worker::GceOrchestrator::with_shared(
                            orch_client,
                            orch_auth,
                            orch_shared,
                        ),
                        orch_shutdown,
                    )
                    .await;
                }));
                let stop_daemon = daemon.clone();
                let stop_shutdown = shutdown_rx.clone();
                runtime_handles.push(tokio::spawn(async move {
                    let _exit_guard = GceWorkerExitGuard(stop_daemon.clone());
                    ultra_control::gce_worker::run_gce_stop_worker(
                        stop_daemon,
                        ultra_control::gce_worker::GceStopWorker::with_shared(
                            stop_client,
                            auth,
                            shared,
                        ),
                        stop_shutdown,
                    )
                    .await;
                }));
            }
            _ => warn!("GCE worker HTTP clients failed to initialize"),
        }
    }
    #[cfg(target_os = "macos")]
    if !collector_cfg.disabled {
        match MacOsPowerBackend::new() {
            Ok(backend) => {
                let handler = Arc::new(DaemonPowerHandler {
                    daemon: daemon.clone(),
                    rt: tokio::runtime::Handle::current(),
                });
                let mut monitor = PowerMonitor::new(Arc::new(backend), handler);
                let mut seq_rx = daemon.subscribe_seq();
                let power_daemon = daemon.clone();
                let mut power_shutdown = shutdown_rx.clone();
                let gce_initial = power_daemon
                    .gce_leases()
                    .await
                    .map(|rows| {
                        rows.into_iter()
                            .filter(|g| is_gce_power_active_state(g.state))
                            .count()
                    })
                    .unwrap_or(0);
                let initial_count = power_daemon
                    .latest_snapshot_arc()
                    .runtime_leases
                    .iter()
                    .filter(|l| is_power_active_state(l.state))
                    .count()
                    + gce_initial;
                if let Err(code) = monitor.sync_active_leases(initial_count) {
                    warn!(code, "initial macOS power assertion sync failed");
                }
                runtime_handles.push(tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            _ = power_shutdown.changed() => {
                                if *power_shutdown.borrow() {
                                    break;
                                }
                            }
                            res = seq_rx.changed() => {
                                if res.is_err() {
                                    break;
                                }
                                let gce_count = power_daemon
                                    .gce_leases()
                                    .await
                                    .map(|rows| {
                                        rows.into_iter()
                                            .filter(|g| is_gce_power_active_state(g.state))
                                            .count()
                                    })
                                    .unwrap_or(0);
                                let count = power_daemon
                                    .latest_snapshot_arc()
                                    .runtime_leases
                                    .iter()
                                    .filter(|l| is_power_active_state(l.state))
                                    .count()
                                    + gce_count;
                                if let Err(code) = monitor.sync_active_leases(count) {
                                    warn!(code, "macOS power assertion sync failed");
                                }
                            }
                        }
                    }
                    drop(monitor);
                }));
            }
            Err(code) => warn!(code, "macOS power monitor disabled"),
        }
    }
    let telemetry_handle = tokio::spawn(run_telemetry_loop(
        daemon.clone(),
        collector_cfg.clone(),
        daemon.sync_notifier(),
        shutdown_rx.clone(),
    ));
    // The v3 socket still refuses runtime changes. IPC v4 takes them over in a later work unit.
    let ipc_sock = sock_path.clone();
    let ipc_daemon = daemon.clone();
    let (ipc_shutdown_tx, ipc_rx) = watch::channel(false);
    let ipc_handle = tokio::spawn(async move {
        if let Err(e) = serve_unix_ipc(&ipc_sock, ipc_daemon, ipc_rx).await {
            warn!("UDS IPC exited with error: {e}");
        }
    });

    info!(
        db = %db_path.display(),
        socket = %sock_path.display(),
        "ultra-daemon single-writer started"
    );

    let sigterm_received = tokio::select! {
        interrupt = tokio::signal::ctrl_c() => {
            interrupt?;
            false
        }
        _ = sigterm.recv() => true,
    };
    let mut workers = vec![reaper_handle, telemetry_handle];
    workers.append(&mut runtime_handles);
    let open_leases = drain_and_close(
        daemon,
        DaemonTasks {
            ipc_shutdown: ipc_shutdown_tx,
            ipc: ipc_handle,
            listeners,
            worker_shutdown: shutdown_tx,
            workers,
        },
    )
    .await;
    // The count comes from the writer after each door closed. An unknown count counts as open.
    let has_nonterminal_leases = open_leases != Some(0);
    let exit_code = exit_code_for_shutdown(sigterm_received, has_nonterminal_leases);
    info!(
        sigterm_received,
        has_nonterminal_leases, exit_code, "ultra-daemon shut down"
    );
    // Release last. `process::exit` runs no destructors, so drop explicitly.
    drop(_ledger_lock);
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Level, exit_code_for_shutdown, log_filter, may_log};

    #[test]
    fn websocket_libraries_stay_at_warn_whatever_rust_log_says() {
        for rust_log in [None, Some("trace"), Some("tungstenite=trace,info")] {
            let text = log_filter(rust_log).to_string();
            assert!(text.contains("tungstenite=warn"), "{rust_log:?}: {text}");
            assert!(
                text.contains("tokio_tungstenite=warn"),
                "{rust_log:?}: {text}"
            );
        }
        for target in ["tungstenite::handshake::client", "tokio_tungstenite"] {
            assert!(!may_log(target, Level::DEBUG), "{target}");
            assert!(!may_log(target, Level::TRACE), "{target}");
            assert!(!may_log(target, Level::INFO), "{target}");
            assert!(may_log(target, Level::WARN), "{target}");
        }
        assert!(may_log("ultra_control::orchestrator", Level::TRACE));
    }

    #[test]
    fn only_sigterm_with_an_unreleased_lease_is_a_failure() {
        assert_eq!(exit_code_for_shutdown(true, true), 1);
        assert_eq!(exit_code_for_shutdown(true, false), 0);
        assert_eq!(exit_code_for_shutdown(false, true), 0);
        assert_eq!(exit_code_for_shutdown(false, false), 0);
    }
}
