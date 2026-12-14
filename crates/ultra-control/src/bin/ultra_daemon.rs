use std::net::SocketAddr;
use std::path::PathBuf;

use tokio::sync::watch;
use tracing::{info, warn};
use ultra_control::colab::{run_outbox_worker, run_settlement_watcher};
use ultra_control::collectors::{CollectorConfig, run_telemetry_loop};
use ultra_control::ipc::serve_unix_ipc;
use ultra_control::pwa::{HttpControlState, live_router, mcp_router, pwa_router};
use ultra_control::reaper::run_reaper_loop;
use ultra_control::runtime::DaemonHandle;
use ultra_control::{default_db_path, default_shm_path, default_socket_path};
use ultra_domain::AdmissionPolicy;
use ultra_engine::{CockpitEngine, read_host_clock};
use ultra_store::{LedgerWriter, OpenMode};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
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

    let now = read_host_clock();
    let writer = LedgerWriter::open_file(&db_path, OpenMode::CreateOrOpen, now.wall_s)?;
    let engine = CockpitEngine::new(writer, AdmissionPolicy::default());
    let daemon = DaemonHandle::spawn_with_shm(engine, Some(&shm_path))?;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let http_state = HttpControlState::new(daemon.clone(), kill_token);

    // Strict 127.0.0.1 loopback-only listeners (NEVER 0.0.0.0!)
    let bind_http = std::env::var("ULTRA_BIND_HTTP").unwrap_or_else(|_| "1".into()) == "1";
    if bind_http {
        let s4010 = http_state.clone();
        let s4011 = http_state.clone();
        let s4012 = http_state.clone();
        tokio::spawn(async move {
            let addr = SocketAddr::from(([127, 0, 0, 1], 4010));
            if let Ok(l) = tokio::net::TcpListener::bind(addr).await {
                info!("live token control surface bound strictly to {addr}");
                let _ = axum::serve(l, live_router(s4010)).await;
            } else {
                warn!("port 127.0.0.1:4010 unavailable");
            }
        });
        tokio::spawn(async move {
            let addr = SocketAddr::from(([127, 0, 0, 1], 4011));
            if let Ok(l) = tokio::net::TcpListener::bind(addr).await {
                info!("MCP policy proxy bound strictly to {addr}");
                let _ = axum::serve(l, mcp_router(s4011)).await;
            } else {
                warn!("port 127.0.0.1:4011 unavailable");
            }
        });
        tokio::spawn(async move {
            let addr = SocketAddr::from(([127, 0, 0, 1], 4012));
            if let Ok(l) = tokio::net::TcpListener::bind(addr).await {
                info!("iPad PWA surface bound strictly to {addr} (Tailscale Serve maps :8443)");
                let _ = axum::serve(l, pwa_router(s4012)).await;
            } else {
                warn!("port 127.0.0.1:4012 unavailable");
            }
        });
    }

    let reaper_handle = tokio::spawn(run_reaper_loop(daemon.clone(), shutdown_rx.clone()));
    let collector_cfg = CollectorConfig::from_env();
    let telemetry_handle = tokio::spawn(run_telemetry_loop(
        daemon.clone(),
        collector_cfg.clone(),
        daemon.sync_notifier(),
        shutdown_rx.clone(),
    ));
    let outbox_handle = (!collector_cfg.disabled)
        .then(|| tokio::spawn(run_outbox_worker(daemon.clone(), shutdown_rx.clone())));
    let settlement_handle = (!collector_cfg.disabled).then(|| {
        tokio::spawn(run_settlement_watcher(
            daemon.clone(),
            shutdown_rx.clone(),
        ))
    });
    let ipc_sock = sock_path.clone();
    let ipc_daemon = daemon.clone();
    let ipc_rx = shutdown_rx.clone();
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

    tokio::signal::ctrl_c().await?;
    let _ = shutdown_tx.send(true);
    let _ = reaper_handle.await;
    let _ = telemetry_handle.await;
    if let Some(h) = outbox_handle {
        let _ = h.await;
    }
    if let Some(h) = settlement_handle {
        let _ = h.await;
    }
    let _ = ipc_handle.await;
    Ok(())
}
