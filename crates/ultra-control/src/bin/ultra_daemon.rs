use std::net::SocketAddr;
use std::path::PathBuf;

use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tracing::{info, warn};
use ultra_control::collectors::{CollectorConfig, run_telemetry_loop};
use ultra_control::ipc::serve_unix_ipc;
use ultra_control::lock::LedgerLock;
use ultra_control::pwa::{HttpControlState, live_router, mcp_router, pwa_router};
use ultra_control::reaper::run_reaper_loop;
use ultra_control::runtime::DaemonHandle;
use ultra_control::{default_db_path, default_shm_path, default_socket_path};
use ultra_domain::AdmissionPolicy;
use ultra_engine::{CockpitEngine, read_host_clock};
use ultra_store::{LedgerWriter, OpenMode};

/// Process exit code after a shutdown signal. `SIGTERM` while a lease is not released is a
/// failure (1). All other shutdowns are clean (0).
fn exit_code_for_shutdown(sigterm_received: bool, has_nonterminal_leases: bool) -> i32 {
    i32::from(sigterm_received && has_nonterminal_leases)
}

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

    // Lock first: a second daemon must not touch the ledger, the status SHM or the live socket.
    let _ledger_lock = LedgerLock::acquire_for_db(&db_path)?;
    // Install the handler before the socket exists. Until then, SIGTERM ends the process at once.
    let mut sigterm = signal(SignalKind::terminate())?;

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
    // This daemon observes Colab only. Pending runtime commands stay in the ledger.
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

    let sigterm_received = tokio::select! {
        interrupt = tokio::signal::ctrl_c() => {
            interrupt?;
            false
        }
        _ = sigterm.recv() => true,
    };
    // Every lease state other than RELEASED stays in `active_leases`.
    let has_nonterminal_leases = !daemon.latest_snapshot().active_leases.is_empty();
    let exit_code = exit_code_for_shutdown(sigterm_received, has_nonterminal_leases);
    info!(
        sigterm_received,
        has_nonterminal_leases, exit_code, "ultra-daemon shutting down"
    );

    let _ = shutdown_tx.send(true);
    let _ = reaper_handle.await;
    let _ = telemetry_handle.await;
    let _ = ipc_handle.await;
    drop(daemon);
    // Release last. `process::exit` runs no destructors, so drop explicitly.
    drop(_ledger_lock);
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::exit_code_for_shutdown;

    #[test]
    fn only_sigterm_with_an_unreleased_lease_is_a_failure() {
        assert_eq!(exit_code_for_shutdown(true, true), 1);
        assert_eq!(exit_code_for_shutdown(true, false), 0);
        assert_eq!(exit_code_for_shutdown(false, true), 0);
        assert_eq!(exit_code_for_shutdown(false, false), 0);
    }
}
