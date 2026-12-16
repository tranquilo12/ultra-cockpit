//! The ordered end of the daemon: close each door first, then count what is still open.

use tokio::sync::watch;
use tokio::task::JoinHandle;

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

/// Refuse new connections and new leases, finish the IPC requests, close the proxies, end the
/// workers, then count the open leases in the last job of the writer thread.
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
    daemon.shutdown_and_count_open().await
}
