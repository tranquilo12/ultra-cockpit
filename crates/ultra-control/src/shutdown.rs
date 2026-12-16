//! The ordered end of the daemon: close each door first, then count what is still open.

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::warn;

use crate::runtime::DaemonHandle;

/// The tasks of one daemon that a shutdown ends.
pub struct DaemonTasks {
    /// Ends the accept loop of the IPC socket, before the workers end.
    pub ipc_shutdown: watch::Sender<bool>,
    pub ipc: JoinHandle<()>,
    /// The HTTP listeners. They are aborted: a graceful end would wait for open event streams.
    pub listeners: Vec<JoinHandle<()>>,
    pub worker_shutdown: watch::Sender<bool>,
    pub workers: Vec<JoinHandle<()>>,
}

/// Refuse new connections and new leases, close the proxies, end the workers, count the open
/// leases on the writer thread and close the ledger.
///
/// Returns that count, or `None` if the ledger could not be read. No lease can appear after the
/// count: each admission job ran before it, or saw that admissions are closed.
pub async fn drain_and_close(daemon: DaemonHandle, tasks: DaemonTasks) -> Option<usize> {
    daemon.close_admissions();
    let _ = tasks.ipc_shutdown.send(true);
    for listener in &tasks.listeners {
        listener.abort();
    }
    let _ = tasks.ipc.await;
    for listener in tasks.listeners {
        let _ = listener.await;
    }
    daemon.revoke_proxies();
    let _ = tasks.worker_shutdown.send(true);
    for worker in tasks.workers {
        let _ = worker.await;
    }
    let open = daemon
        .open_lease_count()
        .await
        .inspect_err(|error| warn!(%error, "cannot count the open leases"))
        .ok();
    daemon.shutdown().await;
    open
}
