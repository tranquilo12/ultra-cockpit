//! Calibration C1: one fixed, read-only diagnostic on one runtime.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::attacher::Attacher;
use crate::auth::VerifiedSession;
use crate::error::ProviderError;
use crate::jupyter::JupyterClient;
use crate::types::ConnectionInfo;

/// The only program that C1 runs. An approval binds to its SHA-256.
///
/// It reads the GPU name and memory, the RAM size and the listening TCP sockets. It writes no
/// file, opens no connection and reads no credential.
pub const CANONICAL_C1_DIAGNOSTIC_SCRIPT: &str = include_str!("c1_diagnostic.py");

/// The only program that G2 runs. An approval binds to its SHA-256.
///
/// It spawns a local child process that traps `SIGTERM`, suspends it with `SIGSTOP`, verifies it
/// stays in state `T` while `SIGTERM` is queued for 2 s, resumes it with `SIGCONT`, and verifies
/// `SIGTERM` delivery, checkpoint flush+fsync, cleanup, and exit code 0.
pub const CANONICAL_G2_SIGNAL_PROBE_SCRIPT: &str = include_str!("g2_signal_probe.py");

/// Longest time for the diagnostic execution.
pub const C1_EXECUTION_TIMEOUT: Duration = Duration::from_secs(60);

pub fn canonical_c1_diagnostic_sha256() -> String {
    hex::encode(Sha256::digest(CANONICAL_C1_DIAGNOSTIC_SCRIPT.as_bytes()))
}

pub fn canonical_g2_signal_probe_sha256() -> String {
    hex::encode(Sha256::digest(CANONICAL_G2_SIGNAL_PROBE_SCRIPT.as_bytes()))
}

/// Pinned programs executable through the Human-Gated `Calibration` approval flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalibrationProgram {
    C1,
    G2Signal,
}

impl CalibrationProgram {
    pub fn from_sha256(sha256: &str) -> Option<Self> {
        if sha256 == canonical_c1_diagnostic_sha256() {
            Some(Self::C1)
        } else if sha256 == canonical_g2_signal_probe_sha256() {
            Some(Self::G2Signal)
        } else {
            None
        }
    }

    pub fn sha256(self) -> String {
        match self {
            Self::C1 => canonical_c1_diagnostic_sha256(),
            Self::G2Signal => canonical_g2_signal_probe_sha256(),
        }
    }

    pub const fn script(self) -> &'static str {
        match self {
            Self::C1 => CANONICAL_C1_DIAGNOSTIC_SCRIPT,
            Self::G2Signal => CANONICAL_G2_SIGNAL_PROBE_SCRIPT,
        }
    }

    pub const fn job_label(self) -> &'static str {
        match self {
            Self::C1 => "calibration C1",
            Self::G2Signal => "g2-signal-probe",
        }
    }
}

/// Structured result of the G2 `SIGSTOP`/`SIGTERM`/`SIGCONT` signal-delivery probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct G2SignalReport {
    pub child_pid: u32,
    pub stopped_state: String,
    pub stayed_stopped_after_sigterm: bool,
    pub sigterm_queued_ms: u64,
    pub sigterm_received_after_sigcont: bool,
    pub checkpoint_written: bool,
    pub checkpoint_cleaned: bool,
    pub exit_code: i32,
    pub elapsed_ms: u64,
    /// Image version from the provider, not from the runtime's own output.
    pub runtime_version: Option<String>,
    /// Strictly evaluated in Rust from the measured fields.
    pub g2_passed: bool,
}

impl G2SignalReport {
    pub fn summary(&self) -> String {
        if self.g2_passed {
            format!(
                "SIGSTOP state={}, SIGTERM queued {}ms, SIGCONT handled+checkpointed (exit {} in {}ms)",
                self.stopped_state, self.sigterm_queued_ms, self.exit_code, self.elapsed_ms
            )
        } else {
            let state = if self.stopped_state.is_empty() {
                "none"
            } else {
                &self.stopped_state
            };
            format!(
                "G2 failed: state={state}, stayed_stopped={}, queued={}ms, handled={}, ckpt_written={}, ckpt_cleaned={}, exit={}",
                self.stayed_stopped_after_sigterm,
                self.sigterm_queued_ms,
                self.sigterm_received_after_sigcont,
                self.checkpoint_written,
                self.checkpoint_cleaned,
                self.exit_code
            )
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TcpListenerRecord {
    /// `tcp` or `tcp6`.
    pub proto: String,
    pub local_addr: String,
    pub port: u16,
    pub is_loopback: bool,
}

const MAX_REPORTED_LISTENERS: usize = 16;

impl TcpListenerRecord {
    /// The script and the address must both say loopback.
    pub fn confirmed_loopback(&self) -> bool {
        self.is_loopback
            && self
                .local_addr
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.to_canonical().is_loopback())
    }

    /// Narrow allowlist of Google Colab's built-in managed container listeners observed on live
    /// runtimes (`tcp6:[::]:8080`, `tcp:172.28.0.2:6000`, `tcp:172.28.0.2:9000`).
    ///
    /// Any other non-loopback listener (SSH on `:22`, arbitrary wildcard ports, other container
    /// ports, other subnets, or a script falsely claiming `is_loopback == true`) remains rejected.
    pub fn is_allowed_colab_listener(&self) -> bool {
        if self.is_loopback {
            return false;
        }
        let Ok(ip) = self.local_addr.parse::<IpAddr>() else {
            return false;
        };
        let canonical = ip.to_canonical();
        match (self.proto.as_str(), canonical, self.port) {
            ("tcp" | "tcp6", addr, 8080) if addr.is_unspecified() => true,
            ("tcp", IpAddr::V4(v4), 6000 | 9000) => {
                let octets = v4.octets();
                octets[0] == 172 && octets[1] == 28
            }
            _ => false,
        }
    }

    /// True iff this listener passes Gate G4 (confirmed loopback or an explicitly allowlisted
    /// Colab managed container listener).
    pub fn passes_g4(&self) -> bool {
        self.confirmed_loopback() || self.is_allowed_colab_listener()
    }

    /// Strict canonical representation (`tcp:0.0.0.0:8080` or `tcp6:[::]:8080`), never echoing
    /// arbitrary untrusted text if `proto` or `local_addr` fails validation.
    pub fn sanitized_endpoint(&self) -> String {
        let proto = match self.proto.as_str() {
            "tcp" => "tcp",
            "tcp6" => "tcp6",
            _ => "other",
        };
        match self.local_addr.parse::<IpAddr>() {
            Ok(IpAddr::V4(v4)) => format!("{proto}:{v4}:{}", self.port),
            Ok(IpAddr::V6(v6)) => format!("{proto}:[{v6}]:{}", self.port),
            Err(_) => format!("{proto}:<invalid>:{}", self.port),
        }
    }
}

fn format_listeners(mut endpoints: Vec<String>) -> String {
    endpoints.sort();
    let total = endpoints.len();
    let shown: Vec<String> = endpoints.into_iter().take(MAX_REPORTED_LISTENERS).collect();
    let mut joined = shown.join(",");
    if total > MAX_REPORTED_LISTENERS {
        joined.push_str(&format!(",+{}more", total - MAX_REPORTED_LISTENERS));
    }
    joined
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationDiagnosticReport {
    pub gpu_name: Option<String>,
    pub vram_mb: Option<u64>,
    pub ram_mb: Option<u64>,
    /// Image version from the provider, not from the runtime's own output.
    pub runtime_version: Option<String>,
    pub tcp_listeners: Vec<TcpListenerRecord>,
    /// Every listening socket is loopback or an allowlisted Colab container socket. False if the
    /// socket table was not read.
    pub g4_passed: bool,
}

impl CalibrationDiagnosticReport {
    /// Sorted, strictly sanitized `proto:addr:port` list of every non-loopback listener.
    pub fn non_loopback_summary(&self) -> String {
        let endpoints = self
            .tcp_listeners
            .iter()
            .filter(|l| !l.confirmed_loopback())
            .map(TcpListenerRecord::sanitized_endpoint)
            .collect();
        format_listeners(endpoints)
    }

    /// Sorted, strictly sanitized `proto:addr:port` list of every listener that violates Gate G4.
    pub fn disallowed_listeners_summary(&self) -> String {
        let endpoints = self
            .tcp_listeners
            .iter()
            .filter(|l| !l.passes_g4())
            .map(TcpListenerRecord::sanitized_endpoint)
            .collect();
        format_listeners(endpoints)
    }

    /// Sorted, strictly sanitized `proto:addr:port` list of all reported TCP listeners.
    pub fn all_listeners_summary(&self) -> String {
        let endpoints = self
            .tcp_listeners
            .iter()
            .map(TcpListenerRecord::sanitized_endpoint)
            .collect();
        format_listeners(endpoints)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CalibrationError {
    #[error("the approved diagnostic hash does not match this program")]
    DiagnosticHashMismatch,
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error("the diagnostic output is not the expected report")]
    MalformedReport,
    /// The diagnostic ran, but its kernel can still exist.
    #[error("the kernel was not deleted: {source}")]
    KernelCleanup {
        report: Box<CalibrationDiagnosticReport>,
        source: ProviderError,
    },
    /// The G2 signal probe ran, but its kernel can still exist.
    #[error("the G2 kernel was not deleted: {source}")]
    G2KernelCleanup {
        report: Box<G2SignalReport>,
        source: ProviderError,
    },
}

/// Result of the read-only pre-probe Jupyter proxy check.
#[derive(Debug, Clone)]
pub enum ProxyCheckOutcome {
    /// `GET /api/kernels` succeeded; reuse this `ConnectionInfo` for the G4 probe.
    Ready(ConnectionInfo),
    /// The runtime exists on Colab, but its Jupyter proxy is still cold-booting.
    WarmingUp(ProviderError),
}

fn is_proxy_warmup_error(error: &ProviderError) -> bool {
    match error {
        ProviderError::Timeout | ProviderError::Connect | ProviderError::Transport => true,
        ProviderError::Status { status, .. } => {
            matches!(status, 404 | 408 | 429 | 500..=599)
        }
        _ => false,
    }
}

/// Runs C1. It holds an attacher only, so it cannot start or delete a runtime.
pub struct CalibrationExecutor<'a, A: Attacher> {
    attacher: &'a A,
    timeout: Duration,
}

impl<'a, A: Attacher> CalibrationExecutor<'a, A> {
    pub fn new(attacher: &'a A) -> Self {
        Self {
            attacher,
            timeout: C1_EXECUTION_TIMEOUT,
        }
    }

    /// Change the execution limit. A value above [`C1_EXECUTION_TIMEOUT`] has no effect.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout.min(C1_EXECUTION_TIMEOUT);
        self
    }

    async fn fetch_connection(
        &self,
        session: &VerifiedSession,
        runtime_name: &str,
    ) -> Result<(ConnectionInfo, u64), ProviderError> {
        let fetch_started = Instant::now();
        match self
            .attacher
            .fetch_connection_info(session, runtime_name)
            .await
        {
            Ok(connection) => Ok((connection, elapsed_ms(fetch_started))),
            Err(error) => {
                let fetch_ms = elapsed_ms(fetch_started);
                tracing::warn!(
                    stage = "fetch_connection_failed",
                    fetch_ms,
                    %error,
                    "calibration stage"
                );
                Err(error)
            }
        }
    }

    /// Read-only check that fetches connection info and tests `GET /api/kernels` without starting
    /// a kernel, distinguishing a cold-booting Jupyter proxy from fatal errors.
    pub async fn check_ready(
        &self,
        session: &VerifiedSession,
        runtime_name: &str,
    ) -> Result<ProxyCheckOutcome, ProviderError> {
        let (connection, fetch_ms) = self.fetch_connection(session, runtime_name).await?;
        let runtime_version_present = connection.runtime_version.is_some();
        let jupyter = self.attacher.jupyter(&connection)?;
        let ready_started = Instant::now();
        match jupyter.check_ready().await {
            Ok(()) => {
                let ready_ms = elapsed_ms(ready_started);
                tracing::info!(
                    stage = "proxy_ready",
                    runtime_version_present,
                    fetch_ms,
                    ready_ms,
                    "calibration stage"
                );
                Ok(ProxyCheckOutcome::Ready(connection))
            }
            Err(error) if is_proxy_warmup_error(&error) => {
                let ready_ms = elapsed_ms(ready_started);
                tracing::info!(
                    stage = "proxy_not_ready",
                    runtime_version_present,
                    fetch_ms,
                    ready_ms,
                    %error,
                    "calibration stage"
                );
                Ok(ProxyCheckOutcome::WarmingUp(error))
            }
            Err(error) => {
                let ready_ms = elapsed_ms(ready_started);
                tracing::warn!(
                    stage = "proxy_ready_failed",
                    runtime_version_present,
                    fetch_ms,
                    ready_ms,
                    %error,
                    "calibration stage"
                );
                Err(error)
            }
        }
    }

    /// Check the approved hash, then run the diagnostic once in a new kernel.
    ///
    /// The kernel is deleted after success and after failure. A caller that drops this future
    /// skips the deletion, and the runtime deletion then removes the kernel.
    pub async fn run(
        &self,
        session: &VerifiedSession,
        runtime_name: &str,
        expected_diagnostic_sha256: &str,
    ) -> Result<CalibrationDiagnosticReport, CalibrationError> {
        if expected_diagnostic_sha256 != canonical_c1_diagnostic_sha256() {
            return Err(CalibrationError::DiagnosticHashMismatch);
        }
        let (connection, fetch_ms) = self.fetch_connection(session, runtime_name).await?;
        let runtime_version_present = connection.runtime_version.is_some();
        tracing::info!(
            stage = "connection_fetched",
            runtime_version_present,
            fetch_ms,
            "calibration stage"
        );
        self.run_on_connection(&connection, fetch_ms).await
    }

    /// Check the approved hash, then run the diagnostic once using a previously fetched connection.
    pub async fn run_with_connection(
        &self,
        connection: &ConnectionInfo,
        expected_diagnostic_sha256: &str,
    ) -> Result<CalibrationDiagnosticReport, CalibrationError> {
        if expected_diagnostic_sha256 != canonical_c1_diagnostic_sha256() {
            return Err(CalibrationError::DiagnosticHashMismatch);
        }
        self.run_on_connection(connection, 0).await
    }

    async fn run_on_connection(
        &self,
        connection: &ConnectionInfo,
        fetch_ms: u64,
    ) -> Result<CalibrationDiagnosticReport, CalibrationError> {
        let runtime_version_present = connection.runtime_version.is_some();
        let jupyter = self.attacher.jupyter(connection)?;
        let create_started = Instant::now();
        let kernel = match jupyter.create_kernel().await {
            Ok(kernel) => kernel,
            Err(error) => {
                let create_kernel_ms = elapsed_ms(create_started);
                tracing::warn!(
                    stage = "create_kernel_failed",
                    runtime_version_present,
                    fetch_ms,
                    create_kernel_ms,
                    %error,
                    "calibration stage"
                );
                return Err(error.into());
            }
        };
        let create_kernel_ms = elapsed_ms(create_started);
        tracing::info!(
            stage = "kernel_created",
            runtime_version_present,
            fetch_ms,
            create_kernel_ms,
            "calibration stage"
        );
        let diagnose_started = Instant::now();
        let report = self
            .diagnose(&jupyter, &kernel, connection.runtime_version.clone())
            .await;
        let diagnose_ms = elapsed_ms(diagnose_started);
        match &report {
            Ok(report) => tracing::info!(
                stage = "diagnose_ok",
                runtime_version_present,
                g4_passed = report.g4_passed,
                tcp_listeners_count = report.tcp_listeners.len(),
                disallowed_listeners = %report.disallowed_listeners_summary(),
                non_loopback_listeners = %report.non_loopback_summary(),
                all_listeners = %report.all_listeners_summary(),
                gpu_detected = report.gpu_name.is_some(),
                vram_mb = report.vram_mb,
                ram_mb = report.ram_mb,
                fetch_ms,
                create_kernel_ms,
                diagnose_ms,
                "calibration stage"
            ),
            Err(error) => tracing::warn!(
                stage = "diagnose_failed",
                runtime_version_present,
                fetch_ms,
                create_kernel_ms,
                diagnose_ms,
                %error,
                "calibration stage"
            ),
        }
        let cleanup_started = Instant::now();
        let cleanup = delete_with_one_retry(&jupyter, &kernel).await;
        let cleanup_ms = elapsed_ms(cleanup_started);
        tracing::info!(
            stage = "kernel_cleanup",
            runtime_version_present,
            fetch_ms,
            create_kernel_ms,
            diagnose_ms,
            cleanup_ms,
            cleanup_ok = cleanup.is_ok(),
            "calibration stage"
        );
        match (report, cleanup) {
            (Ok(report), Ok(())) => Ok(report),
            (Ok(report), Err(source)) => Err(CalibrationError::KernelCleanup {
                report: Box::new(report),
                source,
            }),
            (Err(error), cleanup) => {
                if let Err(source) = cleanup {
                    tracing::warn!(%source, "the diagnostic kernel was not deleted");
                }
                Err(error)
            }
        }
    }

    /// Check the approved hash, then run the G2 signal probe once in a new kernel.
    pub async fn run_g2(
        &self,
        session: &VerifiedSession,
        runtime_name: &str,
        expected_diagnostic_sha256: &str,
    ) -> Result<G2SignalReport, CalibrationError> {
        if expected_diagnostic_sha256 != canonical_g2_signal_probe_sha256() {
            return Err(CalibrationError::DiagnosticHashMismatch);
        }
        let (connection, fetch_ms) = self.fetch_connection(session, runtime_name).await?;
        let runtime_version_present = connection.runtime_version.is_some();
        tracing::info!(
            stage = "g2_connection_fetched",
            runtime_version_present,
            fetch_ms,
            "calibration stage"
        );
        self.run_g2_on_connection(&connection, fetch_ms).await
    }

    /// Check the approved hash, then run the G2 signal probe once using a previously fetched
    /// connection.
    pub async fn run_g2_with_connection(
        &self,
        connection: &ConnectionInfo,
        expected_diagnostic_sha256: &str,
    ) -> Result<G2SignalReport, CalibrationError> {
        if expected_diagnostic_sha256 != canonical_g2_signal_probe_sha256() {
            return Err(CalibrationError::DiagnosticHashMismatch);
        }
        self.run_g2_on_connection(connection, 0).await
    }

    async fn run_g2_on_connection(
        &self,
        connection: &ConnectionInfo,
        fetch_ms: u64,
    ) -> Result<G2SignalReport, CalibrationError> {
        let runtime_version_present = connection.runtime_version.is_some();
        let jupyter = self.attacher.jupyter(connection)?;
        let create_started = Instant::now();
        let kernel = match jupyter.create_kernel().await {
            Ok(kernel) => kernel,
            Err(error) => {
                let create_kernel_ms = elapsed_ms(create_started);
                tracing::warn!(
                    stage = "g2_create_kernel_failed",
                    runtime_version_present,
                    fetch_ms,
                    create_kernel_ms,
                    %error,
                    "calibration stage"
                );
                return Err(error.into());
            }
        };
        let create_kernel_ms = elapsed_ms(create_started);
        tracing::info!(
            stage = "g2_kernel_created",
            runtime_version_present,
            fetch_ms,
            create_kernel_ms,
            "calibration stage"
        );
        let probe_started = Instant::now();
        let report = match jupyter
            .execute(&kernel, CANONICAL_G2_SIGNAL_PROBE_SCRIPT, self.timeout)
            .await
        {
            Ok(output) => parse_g2_report(&output.stdout, connection.runtime_version.clone()),
            Err(error) => Err(error.into()),
        };
        let probe_ms = elapsed_ms(probe_started);
        match &report {
            Ok(report) => tracing::info!(
                stage = "g2_probe_ok",
                runtime_version_present,
                g2_passed = report.g2_passed,
                stopped_state = %report.stopped_state,
                sigterm_queued_ms = report.sigterm_queued_ms,
                checkpoint_written = report.checkpoint_written,
                checkpoint_cleaned = report.checkpoint_cleaned,
                exit_code = report.exit_code,
                fetch_ms,
                create_kernel_ms,
                probe_ms,
                "calibration stage"
            ),
            Err(error) => tracing::warn!(
                stage = "g2_probe_failed",
                runtime_version_present,
                fetch_ms,
                create_kernel_ms,
                probe_ms,
                %error,
                "calibration stage"
            ),
        }
        let cleanup_started = Instant::now();
        let cleanup = delete_with_one_retry(&jupyter, &kernel).await;
        let cleanup_ms = elapsed_ms(cleanup_started);
        tracing::info!(
            stage = "g2_kernel_cleanup",
            runtime_version_present,
            fetch_ms,
            create_kernel_ms,
            probe_ms,
            cleanup_ms,
            cleanup_ok = cleanup.is_ok(),
            "calibration stage"
        );
        match (report, cleanup) {
            (Ok(report), Ok(())) => Ok(report),
            (Ok(report), Err(source)) => Err(CalibrationError::G2KernelCleanup {
                report: Box::new(report),
                source,
            }),
            (Err(error), cleanup) => {
                if let Err(source) = cleanup {
                    tracing::warn!(%source, "the G2 probe kernel was not deleted");
                }
                Err(error)
            }
        }
    }

    async fn diagnose(
        &self,
        jupyter: &JupyterClient,
        kernel: &str,
        runtime_version: Option<String>,
    ) -> Result<CalibrationDiagnosticReport, CalibrationError> {
        let output = jupyter
            .execute(kernel, CANONICAL_C1_DIAGNOSTIC_SCRIPT, self.timeout)
            .await?;
        parse_report(&output.stdout, runtime_version)
    }
}

async fn delete_with_one_retry(jupyter: &JupyterClient, kernel: &str) -> Result<(), ProviderError> {
    match jupyter.delete_kernel(kernel).await {
        Err(error) if error.is_retryable() => jupyter.delete_kernel(kernel).await,
        result => result,
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn parse_report(
    stdout: &str,
    runtime_version: Option<String>,
) -> Result<CalibrationDiagnosticReport, CalibrationError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Printed {
        gpu_name: Option<String>,
        vram_mb: Option<u64>,
        ram_mb: Option<u64>,
        // `Option` alone would accept a report that omits the field.
        #[serde(deserialize_with = "Option::deserialize")]
        tcp_listeners: Option<Vec<TcpListenerRecord>>,
    }

    let mut lines = stdout.lines().filter(|line| !line.trim().is_empty());
    let (Some(line), None) = (lines.next(), lines.next()) else {
        return Err(CalibrationError::MalformedReport);
    };
    let printed: Printed =
        serde_json::from_str(line).map_err(|_| CalibrationError::MalformedReport)?;
    let g4_passed = printed
        .tcp_listeners
        .as_ref()
        .is_some_and(|all| all.iter().all(TcpListenerRecord::passes_g4));
    Ok(CalibrationDiagnosticReport {
        gpu_name: printed.gpu_name,
        vram_mb: printed.vram_mb,
        ram_mb: printed.ram_mb,
        runtime_version,
        tcp_listeners: printed.tcp_listeners.unwrap_or_default(),
        g4_passed,
    })
}

fn parse_g2_report(
    stdout: &str,
    runtime_version: Option<String>,
) -> Result<G2SignalReport, CalibrationError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Printed {
        child_pid: u32,
        stopped_state: String,
        stayed_stopped_after_sigterm: bool,
        sigterm_queued_ms: u64,
        sigterm_received_after_sigcont: bool,
        checkpoint_written: bool,
        checkpoint_cleaned: bool,
        exit_code: i32,
        elapsed_ms: u64,
    }

    let mut lines = stdout.lines().filter(|line| !line.trim().is_empty());
    let (Some(line), None) = (lines.next(), lines.next()) else {
        return Err(CalibrationError::MalformedReport);
    };
    let printed: Printed =
        serde_json::from_str(line).map_err(|_| CalibrationError::MalformedReport)?;
    let g2_passed = printed.child_pid > 0
        && printed.stopped_state == "T"
        && printed.stayed_stopped_after_sigterm
        && printed.sigterm_queued_ms >= 1_500
        && printed.sigterm_received_after_sigcont
        && printed.checkpoint_written
        && printed.checkpoint_cleaned
        && printed.exit_code == 0;
    Ok(G2SignalReport {
        child_pid: printed.child_pid,
        stopped_state: printed.stopped_state,
        stayed_stopped_after_sigterm: printed.stayed_stopped_after_sigterm,
        sigterm_queued_ms: printed.sigterm_queued_ms,
        sigterm_received_after_sigcont: printed.sigterm_received_after_sigcont,
        checkpoint_written: printed.checkpoint_written,
        checkpoint_cleaned: printed.checkpoint_cleaned,
        exit_code: printed.exit_code,
        elapsed_ms: printed.elapsed_ms,
        runtime_version,
        g2_passed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(listeners: &str) -> CalibrationDiagnosticReport {
        let line =
            format!(r#"{{"gpu_name":null,"vram_mb":null,"ram_mb":1,"tcp_listeners":{listeners}}}"#);
        parse_report(&line, None).unwrap()
    }

    fn listener(address: &str, claimed: bool) -> String {
        format!(r#"[{{"proto":"tcp","local_addr":"{address}","port":1,"is_loopback":{claimed}}}]"#)
    }

    #[test]
    fn g4_needs_a_readable_table_with_loopback_listeners_only() {
        assert!(report("[]").g4_passed);
        assert!(!report("null").g4_passed);
        for address in ["127.0.0.1", "127.8.9.10", "::1", "::ffff:127.0.0.1"] {
            assert!(report(&listener(address, true)).g4_passed, "{address}");
        }
        for address in ["0.0.0.0", "::", "172.28.0.12", "not-an-address"] {
            assert!(!report(&listener(address, true)).g4_passed, "{address}");
        }
        assert!(!report(&listener("127.0.0.1", false)).g4_passed);
    }

    #[test]
    fn only_one_complete_report_line_is_accepted() {
        for stdout in [
            "",
            "{}",
            r#"{"gpu_name":null,"vram_mb":null,"ram_mb":1}"#,
            "warning\n{\"gpu_name\":null,\"vram_mb\":null,\"ram_mb\":1,\"tcp_listeners\":[]}",
        ] {
            assert_eq!(
                parse_report(stdout, None),
                Err(CalibrationError::MalformedReport),
                "{stdout}"
            );
        }
    }

    #[test]
    fn sanitized_listener_summaries_strip_untrusted_text_and_bound_output() {
        let mut listeners = vec![
            TcpListenerRecord {
                proto: "tcp".into(),
                local_addr: "127.0.0.1".into(),
                port: 9000,
                is_loopback: true,
            },
            TcpListenerRecord {
                proto: "tcp".into(),
                local_addr: "0.0.0.0".into(),
                port: 8080,
                is_loopback: false,
            },
            TcpListenerRecord {
                proto: "tcp6".into(),
                local_addr: "::".into(),
                port: 8080,
                is_loopback: false,
            },
            TcpListenerRecord {
                proto: "evil\nline".into(),
                local_addr: "SECRET_TOKEN\r\nfoo".into(),
                port: 1234,
                is_loopback: false,
            },
        ];
        let report = CalibrationDiagnosticReport {
            gpu_name: None,
            vram_mb: None,
            ram_mb: None,
            runtime_version: None,
            tcp_listeners: listeners.clone(),
            g4_passed: false,
        };
        let non_loopback = report.non_loopback_summary();
        assert!(!non_loopback.contains("127.0.0.1:9000"));
        assert!(!non_loopback.contains("SECRET_TOKEN"));
        assert!(!non_loopback.contains("evil"));
        assert_eq!(
            non_loopback,
            "other:<invalid>:1234,tcp6:[::]:8080,tcp:0.0.0.0:8080"
        );
        assert_eq!(
            report.all_listeners_summary(),
            "other:<invalid>:1234,tcp6:[::]:8080,tcp:0.0.0.0:8080,tcp:127.0.0.1:9000"
        );

        listeners.clear();
        for port in 1..=18u16 {
            listeners.push(TcpListenerRecord {
                proto: "tcp".into(),
                local_addr: "0.0.0.0".into(),
                port,
                is_loopback: false,
            });
        }
        let bounded = CalibrationDiagnosticReport {
            gpu_name: None,
            vram_mb: None,
            ram_mb: None,
            runtime_version: None,
            tcp_listeners: listeners,
            g4_passed: false,
        };
        let summary = bounded.non_loopback_summary();
        assert!(summary.ends_with(",+2more"), "{summary}");
        assert_eq!(summary.matches("tcp:0.0.0.0:").count(), 16);
    }

    #[test]
    fn g4_allowlists_exact_colab_container_listeners_and_rejects_others() {
        let entry = |proto: &str, addr: &str, port: u16, is_loopback: bool| {
            serde_json::json!({
                "proto": proto,
                "local_addr": addr,
                "port": port,
                "is_loopback": is_loopback
            })
        };
        let live_colab = serde_json::json!({
            "gpu_name": "NVIDIA L4",
            "vram_mb": 23034,
            "ram_mb": 54229,
            "tcp_listeners": [
                entry("tcp6", "::", 8080, false),
                entry("tcp", "172.28.0.2", 6000, false),
                entry("tcp", "172.28.0.2", 9000, false),
                entry("tcp", "127.0.0.1", 2222, true),
                entry("tcp", "127.0.0.1", 3453, true),
                entry("tcp", "127.0.0.11", 43189, true),
                entry("tcp", "127.0.0.1", 35733, true),
                entry("tcp", "127.0.0.1", 36233, true),
                entry("tcp", "127.0.0.1", 36279, true),
                entry("tcp", "127.0.0.1", 42001, true),
                entry("tcp", "127.0.0.1", 46157, true),
                entry("tcp", "127.0.0.1", 52947, true)
            ]
        })
        .to_string();
        let parsed = parse_report(&live_colab, Some("2026.10".into())).unwrap();
        assert!(parsed.g4_passed);
        assert_eq!(parsed.disallowed_listeners_summary(), "");

        for allowed in [
            ("tcp", "0.0.0.0", 8080, false),
            ("tcp6", "::", 8080, false),
            ("tcp", "172.28.0.12", 6000, false),
            ("tcp", "172.28.255.254", 9000, false),
        ] {
            let json = serde_json::json!({
                "gpu_name": null,
                "vram_mb": null,
                "ram_mb": 1,
                "tcp_listeners": [entry(allowed.0, allowed.1, allowed.2, allowed.3)]
            })
            .to_string();
            assert!(
                parse_report(&json, None).unwrap().g4_passed,
                "expected allowed: {allowed:?}"
            );
        }

        for rejected in [
            ("tcp", "0.0.0.0", 22, false),
            ("tcp6", "::", 22, false),
            ("tcp", "0.0.0.0", 9000, false),
            ("tcp", "0.0.0.0", 6000, false),
            ("tcp6", "::", 9000, false),
            ("tcp", "172.28.0.2", 22, false),
            ("tcp", "172.28.0.2", 8888, false),
            ("tcp", "172.28.0.2", 8080, false),
            ("tcp", "10.0.0.1", 6000, false),
            ("tcp", "172.29.0.2", 6000, false),
            ("tcp", "192.168.1.2", 9000, false),
            ("tcp6", "172.28.0.2", 6000, false),
            ("udp", "0.0.0.0", 8080, false),
            ("tcp", "0.0.0.0", 8080, true),
            ("tcp", "172.28.0.2", 6000, true),
        ] {
            let json = serde_json::json!({
                "gpu_name": null,
                "vram_mb": null,
                "ram_mb": 1,
                "tcp_listeners": [entry(rejected.0, rejected.1, rejected.2, rejected.3)]
            })
            .to_string();
            assert!(
                !parse_report(&json, None).unwrap().g4_passed,
                "expected rejected: {rejected:?}"
            );
        }
        assert!(!report("null").g4_passed);
    }

    #[test]
    fn calibration_program_dispatch_matches_exact_sha256() {
        let c1 = canonical_c1_diagnostic_sha256();
        let g2 = canonical_g2_signal_probe_sha256();
        assert_ne!(c1, g2);
        assert_eq!(
            CalibrationProgram::from_sha256(&c1),
            Some(CalibrationProgram::C1)
        );
        assert_eq!(
            CalibrationProgram::from_sha256(&g2),
            Some(CalibrationProgram::G2Signal)
        );
        assert_eq!(CalibrationProgram::from_sha256("deadbeef"), None);
        assert_eq!(CalibrationProgram::C1.job_label(), "calibration C1");
        assert_eq!(
            CalibrationProgram::G2Signal.job_label(),
            "g2-signal-probe"
        );
        assert_eq!(
            CalibrationProgram::C1.script(),
            CANONICAL_C1_DIAGNOSTIC_SCRIPT
        );
        assert_eq!(
            CalibrationProgram::G2Signal.script(),
            CANONICAL_G2_SIGNAL_PROBE_SCRIPT
        );
    }

    #[test]
    fn g2_report_requires_every_signal_and_checkpoint_invariant() {
        let base = serde_json::json!({
            "child_pid": 4242,
            "stopped_state": "T",
            "stayed_stopped_after_sigterm": true,
            "sigterm_queued_ms": 2005,
            "sigterm_received_after_sigcont": true,
            "checkpoint_written": true,
            "checkpoint_cleaned": true,
            "exit_code": 0,
            "elapsed_ms": 2130
        });
        let pass = parse_g2_report(&base.to_string(), Some("2026.10".into())).unwrap();
        assert!(pass.g2_passed);
        assert_eq!(pass.runtime_version.as_deref(), Some("2026.10"));
        assert!(pass.summary().contains("SIGSTOP state=T"));
        assert!(pass.summary().contains("2005ms"));

        let cases: Vec<(&str, serde_json::Value)> = vec![
            ("child_pid", serde_json::json!(0)),
            ("stopped_state", serde_json::json!("S")),
            ("stayed_stopped_after_sigterm", serde_json::json!(false)),
            ("sigterm_queued_ms", serde_json::json!(1499)),
            ("sigterm_received_after_sigcont", serde_json::json!(false)),
            ("checkpoint_written", serde_json::json!(false)),
            ("checkpoint_cleaned", serde_json::json!(false)),
            ("exit_code", serde_json::json!(1)),
        ];
        for (field, value) in cases {
            let mut mutated = base.clone();
            mutated[field] = value;
            let parsed = parse_g2_report(&mutated.to_string(), None).unwrap();
            assert!(!parsed.g2_passed, "expected fail when {field} mutated");
            assert!(parsed.summary().starts_with("G2 failed:"));
        }

        let mut extra = base.clone();
        extra["extra"] = serde_json::json!(1);
        assert_eq!(
            parse_g2_report(&extra.to_string(), None),
            Err(CalibrationError::MalformedReport)
        );
        assert_eq!(
            parse_g2_report("line1\nline2", None),
            Err(CalibrationError::MalformedReport)
        );
    }

    #[tokio::test]
    async fn calibration_executor_runs_g2_against_simulator_and_rejects_wrong_hash() {
        use std::sync::Arc;

        use crate::auth::{AuthSource, MockKeychainReader, ProfileAuth, SessionManager};
        use crate::simulator::{G2_PASS_REPORT, KernelScript, Simulator, oauth_credential_json};

        let sim = Simulator::start().await.unwrap();
        sim.add_runtime("uc-g2sim", "VARIANT_GPU", "L4");
        sim.set_kernel_script(KernelScript::Report(G2_PASS_REPORT.into()));

        let keychain = Arc::new(MockKeychainReader::default());
        keychain.insert("svc", "acct", oauth_credential_json());
        let sessions = SessionManager::new(sim.config(), keychain).unwrap();
        let session = sessions
            .session(&ProfileAuth {
                profile_id: "per".into(),
                source: AuthSource::OauthKeychain {
                    service: "svc".into(),
                    account: "acct".into(),
                },
                quota_project: Some("sim-quota-project".into()),
                expected_subject_id: None,
            })
            .await
            .unwrap();
        let attacher = crate::attacher::ColabAttacher::new(sim.config()).unwrap();
        let executor = CalibrationExecutor::new(&attacher);

        assert_eq!(
            executor
                .run_g2(
                    &session,
                    "runtimes/uc-g2sim",
                    &canonical_c1_diagnostic_sha256()
                )
                .await,
            Err(CalibrationError::DiagnosticHashMismatch)
        );
        let report = executor
            .run_g2(
                &session,
                "runtimes/uc-g2sim",
                &canonical_g2_signal_probe_sha256(),
            )
            .await
            .unwrap();
        assert!(report.g2_passed);
        assert_eq!(sim.open_kernels(), 0);
        assert_eq!(sim.executed_code(), vec![CANONICAL_G2_SIGNAL_PROBE_SCRIPT]);
    }
}
