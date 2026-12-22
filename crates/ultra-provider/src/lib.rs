//! Direct, capability-separated client for the Colab provider.
//!
//! | Capability | Trait | Client | Can change |
//! |---|---|---|---|
//! | Read account state | [`Observer`] | [`ColabObserver`] | nothing |
//! | Start runtimes | [`Provisioner`] | [`ColabProvisioner`] | creates |
//! | Reach a runtime | [`Attacher`] | [`ColabAttacher`] | its kernels |
//! | Stop runtimes | [`Terminator`] | [`ColabTerminator`] | deletes |
//!
//! Every call takes a [`VerifiedSession`], which only [`SessionManager`] creates. Every client
//! has its own connection pool, ignores proxies, follows no redirect and retries nothing.

pub mod attacher;
pub mod auth;
pub mod calibration;
pub mod config;
pub mod error;
pub mod gate_probes;
pub mod gce;
mod http;
pub mod jupyter;
#[cfg(target_os = "macos")]
mod keychain_macos;
pub mod observer;
pub mod provisioner;
mod resource;
mod rfc3339;
mod runtimes;
mod secret;
pub mod simulator;
pub mod terminator;
pub mod types;
mod wire;

pub use attacher::{Attacher, ColabAttacher};
#[cfg(target_os = "macos")]
pub use auth::MacOsKeychainReader;
pub use auth::{
    AuthError, AuthKind, AuthSource, KeychainReader, MockKeychainReader, ProfileAuth,
    SessionManager, VerifiedSession,
};
pub use calibration::{
    CANONICAL_C1_DIAGNOSTIC_SCRIPT, CANONICAL_G2_SIGNAL_PROBE_SCRIPT, CalibrationDiagnosticReport,
    CalibrationError, CalibrationExecutor, CalibrationProgram, G2SignalReport, ProxyCheckOutcome,
    TcpListenerRecord, canonical_c1_diagnostic_sha256, canonical_g2_signal_probe_sha256,
};
pub use config::EndpointConfig;
pub use error::ProviderError;
pub use gce::{
    GceDeleteOutcome, GceEndpointConfig, GceInsertOpInfo, GceInsertOutcome, GceInsertRequest,
    GceInstanceInfo, GceObserver, GceOperationState, GceProvisioner, GceTerminator, HttpGceClient,
    MAX_MANIFEST_BYTES, MAX_STARTUP_SCRIPT_BYTES, build_insert_payload,
};
pub use jupyter::{ExecutionOutput, JupyterClient, ProxyHttpReply, ProxyWebSocket, ProxyWsMessage};
pub use observer::{ColabObserver, Observer};
pub use provisioner::{ColabProvisioner, DEFAULT_PINNED_RUNTIME_VERSION, Provisioner};
pub use secret::{SecretProxyToken, SecretToken};
pub use terminator::{ColabTerminator, Terminator};
pub use types::{
    Absence, AccountCheck, ConnectionInfo, CreateOutcome, CreateRequest, DeleteOutcome,
    OperationState, RuntimeResource, RuntimeSpecOption, Subscription, UsageReading,
};
