//! Exclusive single-writer daemon control plane:
//! - Private Unix-domain socket IPC (`0700` dir, peer UID verification, protocol version check)
//! - `tokio::sync::watch` latest-value snapshot broadcaster
//! - Priority shutdown channel so snapshot traffic never blocks emergency kills
//! - Localhost-only (`127.0.0.1`) HTTP endpoints for `:4010` (Live tokens), `:4011` (MCP policy
//!   proxy with 7 Draft 2020-12 tools + per-scope single-flight ADC lock), and `:4012` (iPad PWA)
//! - Dual-clock macOS sleep-aware reaper (deadlines and account blindness)
//! - IPC v4 runtime control: orchestrator, stop worker and settlement watcher

pub mod adc;
pub mod attach;
pub mod colab;
pub mod collectors;
pub mod gate_verifiers;
pub mod gce_worker;
pub mod gcp_http;
pub mod ipc;
pub mod lock;
pub mod mcp;
mod monitor;
pub mod orchestrator;
pub mod peer_auth;
pub mod power;
pub mod pwa;
pub mod reaper;
pub mod runtime;
pub mod shutdown;
pub mod stop_worker;

use std::path::PathBuf;

/// Default private runtime directory outside the Git checkout (`~/.local/share/ultra-cockpit`).
pub fn default_state_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join(".local/share/ultra-cockpit")
}

pub fn default_db_path() -> PathBuf {
    default_state_dir().join("cockpit.db")
}

pub fn default_socket_path() -> PathBuf {
    default_state_dir().join("daemon.sock")
}

pub fn default_shm_path() -> PathBuf {
    default_state_dir().join("status.shm")
}
