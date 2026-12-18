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

/// Longest time for the diagnostic execution.
pub const C1_EXECUTION_TIMEOUT: Duration = Duration::from_secs(60);

pub fn canonical_c1_diagnostic_sha256() -> String {
    hex::encode(Sha256::digest(CANONICAL_C1_DIAGNOSTIC_SCRIPT.as_bytes()))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TcpListenerRecord {
    /// `tcp` or `tcp6`.
    pub proto: String,
    pub local_addr: String,
    pub port: u16,
    pub is_loopback: bool,
}

impl TcpListenerRecord {
    /// The script and the address must both say loopback.
    fn confirmed_loopback(&self) -> bool {
        self.is_loopback
            && self
                .local_addr
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.to_canonical().is_loopback())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalibrationDiagnosticReport {
    pub gpu_name: Option<String>,
    pub vram_mb: Option<u64>,
    pub ram_mb: Option<u64>,
    /// Image version from the provider, not from the runtime's own output.
    pub runtime_version: Option<String>,
    pub tcp_listeners: Vec<TcpListenerRecord>,
    /// Every listening socket is on loopback. It is false if the socket table was not read.
    pub g4_passed: bool,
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
        .is_some_and(|all| all.iter().all(TcpListenerRecord::confirmed_loopback));
    Ok(CalibrationDiagnosticReport {
        gpu_name: printed.gpu_name,
        vram_mb: printed.vram_mb,
        ram_mb: printed.ram_mb,
        runtime_version,
        tcp_listeners: printed.tcp_listeners.unwrap_or_default(),
        g4_passed,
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
}
