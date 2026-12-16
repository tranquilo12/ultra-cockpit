//! Start, attach, calibrate and recover runtimes.
//!
//! Each ledger step is one round trip to the ledger thread, and no provider call runs on that
//! thread. The durable order is always intent, then `SENT`, then the request. A step that stops
//! half way is therefore recoverable from the ledger alone.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tracing::{info, warn};
use ultra_contract::{
    AccountProfileView, AccountReading, ApprovalKind, ColabAuth, ColabCheck, ColabInventory,
    ColabIssue, ColabStage, DEFAULT_PROFILE_ID, ExternalRuntime, GateStatus,
};
use ultra_domain::{
    G11Sample, G11Verdict, HardwareSpecKey, LeaseState, MilliCu, SleepPolicy, WorkloadProfile,
    evaluate_attach_g4, evaluate_g11_sample,
};
use ultra_provider::{
    AccountCheck, AuthError, AuthSource, CalibrationDiagnosticReport, CalibrationError,
    CalibrationExecutor, ColabAttacher, ColabObserver, ColabProvisioner, ColabTerminator,
    CreateOutcome, CreateRequest, EndpointConfig, KeychainReader, Observer, OperationState,
    ProfileAuth, ProviderError, Provisioner, RuntimeResource, SessionManager, VerifiedSession,
    canonical_c1_diagnostic_sha256,
};
use ultra_store::{
    AuditSeverity, CreateResolution, CreateSend, GATE_POLICY_REV, GateEvidenceRecord,
    ObservedRuntime, ProviderOpKind, ProviderOpState, ProviderOperationRecord, RuntimeLeaseRecord,
    TrustedGateSource, VerifiedColabReading, evidence_hash, lease_gate_detail,
};
use uuid::Uuid;

use crate::runtime::DaemonHandle;

/// Active time that a burn sample needs before it can unlock G11.
pub const CALIBRATION_SAMPLE_S: i64 = 600;
/// An ambiguous create is sent again only inside this time after its intent.
pub const CREATE_RETRY_WINDOW_S: i64 = 120;
const CREATE_RETRY_SPACING_S: i64 = 10;
/// Shortest time between two absence checks that both count.
pub const ABSENT_CHECK_SPACING_S: i64 = 15;
/// Shortest time between two account reads for an open lease.
const OBSERVE_SPACING_S: i64 = 20;
const MAX_PROBE_FAILURES: u32 = 3;
/// `google.rpc.Code.RESOURCE_EXHAUSTED`: the create operation found no capacity.
const RPC_RESOURCE_EXHAUSTED: i32 = 8;
pub const G1_VALID_S: i64 = 30 * 86_400;
pub const G4_VALID_S: i64 = 30 * 86_400;
pub const G11_VALID_S: i64 = 7 * 86_400;
/// A first sighting this long after the earlier reading leaves time in which the runtime can
/// have run unseen.
const LATE_SIGHTING_S: i64 = 90;
const LOOP_INTERVAL: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Provider runtime
// ---------------------------------------------------------------------------

/// The provider clients of one daemon. Production uses the Google hosts and the macOS Keychain;
/// a test gives loopback endpoints and an in-memory Keychain.
///
/// Building this value reads nothing. A credential is read only when a session is asked for.
pub struct ProviderRuntime {
    config: EndpointConfig,
    sessions: SessionManager,
    observer: ColabObserver,
    provisioner: ColabProvisioner,
    attacher: ColabAttacher,
    /// Take a missing quota project from the local gcloud configuration.
    project_from_gcloud: bool,
}

impl ProviderRuntime {
    pub fn new(
        config: EndpointConfig,
        keychain: Arc<dyn KeychainReader>,
    ) -> Result<Self, ProviderError> {
        Ok(Self {
            sessions: SessionManager::new(config.clone(), keychain)?,
            observer: ColabObserver::new(config.clone())?,
            provisioner: ColabProvisioner::new(config.clone())?,
            attacher: ColabAttacher::new(config.clone())?,
            config,
            project_from_gcloud: false,
        })
    }

    /// The Google hosts and the macOS Keychain.
    #[cfg(target_os = "macos")]
    pub fn production() -> Result<Self, ProviderError> {
        let mut runtime = Self::new(
            EndpointConfig::default(),
            Arc::new(ultra_provider::MacOsKeychainReader),
        )?;
        runtime.project_from_gcloud = true;
        Ok(runtime)
    }

    pub fn provisioner(&self) -> &ColabProvisioner {
        &self.provisioner
    }

    pub(crate) fn attacher(&self) -> &ColabAttacher {
        &self.attacher
    }

    /// A stop client with its own connection pool.
    pub fn new_terminator(&self) -> Result<ColabTerminator, ProviderError> {
        ColabTerminator::new(self.config.clone())
    }

    fn quota_project(&self, account: &AccountProfileView) -> Option<String> {
        if account.gcp_project_id.is_some() || !self.project_from_gcloud {
            return account.gcp_project_id.clone();
        }
        match &account.gcloud_config {
            Some(config) => crate::gcp_http::resolve_gcp_project_for_config(None, Some(config)),
            None if account.profile_id == DEFAULT_PROFILE_ID => {
                crate::gcp_http::resolve_gcp_project_fast(None)
            }
            None => None,
        }
    }

    /// A verified session of `account`. `expected_subject` pins the Google account.
    pub async fn session(
        &self,
        account: &AccountProfileView,
        expected_subject: Option<&str>,
    ) -> Result<Arc<VerifiedSession>, AuthError> {
        let source = match account.colab_auth {
            ColabAuth::Oauth => AuthSource::OauthKeychain {
                service: account.keychain_service.clone(),
                account: account.keychain_account.clone(),
            },
            ColabAuth::Adc => AuthSource::AdcFile {
                path: match &account.adc_credentials_path {
                    Some(path) => PathBuf::from(path),
                    None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                        .join(".config/gcloud/application_default_credentials.json"),
                },
            },
            ColabAuth::Invalid => return Err(AuthError::CredentialsMissing),
        };
        self.sessions
            .session(&ProfileAuth {
                profile_id: account.profile_id.clone(),
                source,
                quota_project: self.quota_project(account),
                expected_subject_id: expected_subject.map(str::to_string),
            })
            .await
    }

    /// Drop the cached token of a profile, so that the next session reads its credential again.
    /// The Google account that the profile is bound to stays.
    pub async fn invalidate_session(&self, profile_id: &str) {
        self.sessions.invalidate(profile_id).await;
    }

    /// Drop the cached token after the provider rejected it.
    pub async fn note_error(&self, profile_id: &str, error: &ProviderError) {
        if *error == ProviderError::Unauthorized {
            self.sessions.invalidate(profile_id).await;
        }
    }
}

/// What a read of one runtime shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Sighting {
    Present(RuntimeResource),
    /// The direct read found nothing and the complete inventory omits the name.
    Absent,
    /// A read failed. Nothing is proven.
    Unknown,
}

pub(crate) async fn sight(
    provider: &ProviderRuntime,
    session: &VerifiedSession,
    name: &str,
) -> Sighting {
    match provider.provisioner.get_runtime(session, name).await {
        Ok(Some(runtime)) => Sighting::Present(runtime),
        Ok(None) => match provider.observer.runtime_inventory(session).await {
            Some(list) => list
                .into_iter()
                .find(|runtime| runtime.name == name)
                .map_or(Sighting::Absent, Sighting::Present),
            None => Sighting::Unknown,
        },
        Err(error) => {
            provider.note_error(session.profile_id(), &error).await;
            Sighting::Unknown
        }
    }
}

// ---------------------------------------------------------------------------
// Account observation
// ---------------------------------------------------------------------------

fn auth_issue(error: &AuthError) -> (ColabStage, ColabIssue) {
    match error {
        AuthError::CredentialsMissing => (ColabStage::Credentials, ColabIssue::CredentialsMissing),
        AuthError::KeychainInteractionNotAllowed | AuthError::KeychainFailed { .. } => {
            (ColabStage::Credentials, ColabIssue::CredentialStore)
        }
        AuthError::MalformedCredentials(_) | AuthError::UnsupportedCredentialType => {
            (ColabStage::Credentials, ColabIssue::Configuration)
        }
        AuthError::RefreshRejected { .. } => (ColabStage::Credentials, ColabIssue::Rejected),
        AuthError::SubjectMismatch => (ColabStage::Identity, ColabIssue::Identity),
        AuthError::RefreshUnavailable(_) => (ColabStage::Credentials, ColabIssue::Network),
        AuthError::IdentityUnavailable(_) => (ColabStage::Identity, ColabIssue::Network),
    }
}

fn provider_issue(error: &ProviderError) -> ColabIssue {
    match error {
        ProviderError::Timeout => ColabIssue::Timeout,
        ProviderError::Unauthorized => ColabIssue::Rejected,
        ProviderError::Status { status: 403, .. } => ColabIssue::Permission,
        ProviderError::Malformed(_) | ProviderError::BodyTooLarge => ColabIssue::InvalidReading,
        ProviderError::QuotaProjectMissing => ColabIssue::ProjectUnavailable,
        ProviderError::SubjectMismatch => ColabIssue::Identity,
        _ => ColabIssue::Network,
    }
}

/// The hardware label of the CLI adapter, for example `GPU L4 STANDARD`.
fn hardware_label(key: &HardwareSpecKey) -> String {
    format!(
        "{} {} {}",
        key.variant.trim_start_matches("VARIANT_"),
        key.accelerator,
        key.shape.trim_start_matches("SHAPE_")
    )
}

fn check_from(auth: ColabAuth, wall_s: i64, account: &AccountCheck) -> ColabCheck {
    let reading = account.usage.as_ref().ok().map(|usage| AccountReading {
        observed_wall_s: wall_s,
        balance_mcu: usage.balance_mcu,
        rate_mcu_h: usage.rate_mcu_h,
        active_assignments: usage.assignments_count,
    });
    ColabCheck {
        checked_wall_s: wall_s,
        auth,
        account_id: Some(account.verified_subject_id.clone()),
        stage: ColabStage::Usage,
        issue: account.usage.as_ref().err().map(provider_issue),
        reading,
        inventory: ColabInventory {
            tier: account.subscription.as_ref().ok().map(|s| s.tier.clone()),
            subscription_error: account.subscription.as_ref().err().map(provider_issue),
            runtimes: account.runtime_inventory.as_ref().map(|list| {
                list.iter()
                    .map(|runtime| ExternalRuntime {
                        name: runtime.name.clone(),
                        hardware: hardware_label(&runtime.spec),
                    })
                    .collect()
            }),
            runtimes_error: account
                .runtime_inventory
                .is_none()
                .then_some(ColabIssue::Network),
            eligible: account.runtime_specs.as_ref().ok().map(|specs| {
                specs
                    .iter()
                    .filter(|spec| spec.eligible)
                    .map(|spec| hardware_label(&spec.key))
                    .collect()
            }),
            eligibility_error: account.runtime_specs.as_ref().err().map(provider_issue),
        },
    }
}

/// Read one account through the provider and record the result: the check, the hardware
/// eligibility and runtimes that no lease asked for.
///
/// A failed read is recorded as a failed check, so call this only when the runtime control
/// features are in use.
pub async fn observe_profile(daemon: &DaemonHandle, profile_id: &str) -> Result<(), String> {
    let provider = daemon
        .provider()
        .ok_or_else(|| "Provider access is disabled.".to_string())?;
    let account = daemon
        .account(profile_id)
        .await
        .ok_or_else(|| format!("Unknown account profile: {profile_id}"))?;
    let session = provider
        .session(&account, account.verified_subject_id.as_deref())
        .await;
    let read = match &session {
        Ok(session) => match provider.observer.check_account(session).await {
            Ok(read) => Ok(read),
            Err(error) => {
                provider.note_error(profile_id, &error).await;
                Err((ColabStage::Identity, provider_issue(&error)))
            }
        },
        Err(error) => Err(auth_issue(error)),
    };
    let wall_s = daemon.now().wall_s;
    let check = match &read {
        Ok(read) => check_from(account.colab_auth, wall_s, read),
        Err((stage, issue)) => ColabCheck {
            checked_wall_s: wall_s,
            auth: account.colab_auth,
            account_id: None,
            stage: *stage,
            issue: Some(*issue),
            reading: None,
            inventory: ColabInventory::default(),
        },
    };
    let failure = check.issue;
    if !daemon.record_colab_for_profile(profile_id, check).await {
        return Err("The account check could not be saved.".into());
    }
    if let Ok(read) = read {
        let specs: Option<Vec<(HardwareSpecKey, bool)>> = read
            .runtime_specs
            .ok()
            .map(|specs| specs.into_iter().map(|s| (s.key, s.eligible)).collect());
        let runtimes = read.runtime_inventory.unwrap_or_default();
        let (profile, subject) = (profile_id.to_string(), read.verified_subject_id);
        daemon
            .ledger(move |writer| {
                if let Some(specs) = specs {
                    writer.upsert_hardware_eligibility(&specs, wall_s)?;
                }
                let mut reappeared = false;
                for runtime in &runtimes {
                    if let Some(id) = runtime.name.strip_prefix("runtimes/") {
                        reappeared |= writer.record_unowned_runtime(
                            &profile,
                            &subject,
                            id,
                            &runtime.spec.canonical_key(),
                            wall_s,
                        )?;
                    }
                }
                Ok(reappeared)
            })
            .await
            .map_err(|error| error.to_string())
            .map(|reappeared| {
                if reappeared {
                    warn!(profile_id, "a removed runtime appeared again; deleting it");
                    daemon.stop_notifier().notify_one();
                }
            })?;
    }
    match failure {
        None => Ok(()),
        Some(issue) => Err(format!("The account check failed: {issue:?}")),
    }
}

// ---------------------------------------------------------------------------
// Burn measurement and gate evidence
// ---------------------------------------------------------------------------

/// The live rate of such a reading belongs to more than one runtime.
fn is_shared(reading: &VerifiedColabReading) -> bool {
    reading.active_assignments > 1 || reading.runtimes_listed_count.is_some_and(|n| n > 1)
}

/// The burn sample of one lease from the verified readings up to `to_wall_s`.
///
/// `None` without a sighted runtime and a reading from before its first sighting. The time that
/// the provider needed to create the runtime does not count as active time. After a late first
/// sighting the balance change can hold use from before it, so it covers that time too.
pub(crate) async fn measure_burn(
    daemon: &DaemonHandle,
    lease: &RuntimeLeaseRecord,
    to_wall_s: i64,
) -> Option<G11Sample> {
    let subject = lease.verified_subject_id.clone()?;
    // An absence check also writes a first-seen time, so ask for the runtime itself.
    lease.runtime_id.as_ref()?;
    let from = lease.runtime_first_seen_wall_s?;
    let profile = lease.profile_id.clone();
    let window = daemon
        .ledger_read(move |writer| {
            writer.verified_readings_from_baseline(&profile, &subject, from, to_wall_s)
        })
        .await
        .ok()?;
    let (first, latest) = (window.first()?, window.last()?);
    // Without a reading from before the sighting there is no baseline.
    if first.checked_wall_s > from {
        return None;
    }
    // The runtime did its work until the stop. Its balance change runs until the removal.
    let active_to = lease
        .stop_requested_wall_s
        .or(lease.release_confirmed_wall_s)
        .map_or(latest.checked_wall_s, |at| at.min(latest.checked_wall_s));
    let window_to = lease
        .release_confirmed_wall_s
        .unwrap_or(latest.checked_wall_s);
    let seconds = |since: i64, to: i64| u64::try_from(to.saturating_sub(since)).unwrap_or(0);
    let window_from = if from - first.checked_wall_s > LATE_SIGHTING_S {
        lease.created_wall_s.max(first.checked_wall_s)
    } else {
        from
    };
    Some(G11Sample {
        active_s: seconds(from, active_to),
        window_s: seconds(window_from, window_to),
        delta_mcu: first.balance_mcu.0 - latest.balance_mcu.0,
        live_rate_max_mcu_h: window
            .iter()
            .filter(|r| r.checked_wall_s >= from && r.checked_wall_s <= active_to)
            .filter(|r| !is_shared(r))
            .map(|r| r.rate_mcu_h)
            .max()
            .unwrap_or(MilliCu::ZERO),
        external_activity: window.iter().any(is_shared),
        balance_increased: window
            .windows(2)
            .any(|pair| pair[1].balance_mcu > pair[0].balance_mcu),
    })
}

/// The one G11 rule for a sample of this lease: a production lease has a planned maximum rate.
pub(crate) fn g11_verdict(lease: &RuntimeLeaseRecord, sample: &G11Sample) -> G11Verdict {
    let planned = (lease.workload != WorkloadProfile::Calibration).then_some(lease.rate_max_mcu_h);
    evaluate_g11_sample(sample, planned)
}

/// One gate result about the runtime of `lease`.
pub(crate) struct Evidence {
    pub gate_id: &'static str,
    pub status: GateStatus,
    pub source: TrustedGateSource,
    pub image_version: Option<String>,
    pub valid_s: i64,
    pub summary: String,
}

pub(crate) async fn record_gate(
    daemon: &DaemonHandle,
    lease: &RuntimeLeaseRecord,
    evidence: Evidence,
) -> bool {
    let Some(subject) = lease.verified_subject_id.clone() else {
        return false;
    };
    let now = daemon.now().wall_s;
    let (profile, hardware, lease_id) = (
        lease.profile_id.clone(),
        lease.hardware_key.clone(),
        lease.lease_id.clone(),
    );
    let result = daemon
        .ledger(move |writer| {
            let hash = evidence_hash(&[
                evidence.gate_id,
                evidence.status.as_str(),
                &subject,
                &hardware,
                evidence.image_version.as_deref().unwrap_or(""),
                &lease_id,
                &evidence.summary,
            ]);
            writer.record_gate_evidence_v6(&GateEvidenceRecord {
                profile_id: &profile,
                gate_id: evidence.gate_id,
                status: evidence.status,
                tail_s_unlocked: None,
                evidence_summary: &evidence.summary,
                detail: &lease_gate_detail(&lease_id),
                verified_wall_s: now,
                verified_subject_id: &subject,
                hardware_key: Some(&hardware),
                image_version: evidence.image_version.as_deref(),
                policy_rev: GATE_POLICY_REV,
                expires_wall_s: Some(now + evidence.valid_s),
                evidence_hash: &hash,
                source: evidence.source,
            })
        })
        .await;
    result
        .inspect_err(|error| warn!(gate = evidence.gate_id, %error, "gate evidence not saved"))
        .is_ok()
}

/// G1 is the time from the stop request to the confirmed removal. It counts only if the provider
/// accepted a delete of this lease: a `404` shows no teardown.
pub(crate) async fn record_g1_teardown(
    daemon: &DaemonHandle,
    lease: &RuntimeLeaseRecord,
    confirmed_wall_s: i64,
) {
    let Some(req_s) = lease.stop_requested_wall_s else {
        return;
    };
    if lease.runtime_id.is_none() {
        return;
    }
    let id = lease.lease_id.clone();
    let accepted = daemon
        .ledger_read(move |writer| writer.delete_was_accepted(&id))
        .await
        .inspect_err(|error| warn!(%error, "cannot read the delete record"))
        .unwrap_or(false);
    if !accepted {
        return;
    }
    let teardown_s = confirmed_wall_s.saturating_sub(req_s);
    let status = if teardown_s <= 900 {
        GateStatus::Pass
    } else {
        GateStatus::Fail
    };
    let _ = record_gate(
        daemon,
        lease,
        Evidence {
            gate_id: "G1",
            status,
            source: gate_source(lease),
            image_version: lease.image_version.clone(),
            valid_s: G1_VALID_S,
            summary: format!("runtime teardown confirmed in {teardown_s}s"),
        },
    )
    .await;
}

fn gate_source(lease: &RuntimeLeaseRecord) -> TrustedGateSource {
    if lease.workload == WorkloadProfile::Calibration {
        TrustedGateSource::CalibrationExecutor
    } else {
        TrustedGateSource::DaemonInternal
    }
}

/// True if this account and hardware hold a G11 pass that admission still accepts.
async fn holds_current_g11_pass(daemon: &DaemonHandle, lease: &RuntimeLeaseRecord) -> bool {
    let Some(subject) = lease.verified_subject_id.clone() else {
        return false;
    };
    let (profile, hardware) = (lease.profile_id.clone(), lease.hardware_key.clone());
    let now = daemon.now().wall_s;
    daemon
        .ledger_read(move |writer| {
            writer.is_gate_current_v6(
                &profile,
                "G11",
                &subject,
                Some(&hardware),
                None,
                GATE_POLICY_REV,
                now,
            )
        })
        .await
        .unwrap_or(false)
}

/// Record what `verdict` says about G11 and, for a calibration, store the rate. False if no gate
/// result was recorded.
pub(crate) async fn record_g11(
    daemon: &DaemonHandle,
    lease: &RuntimeLeaseRecord,
    sample: &G11Sample,
    verdict: G11Verdict,
    vram_mb: Option<u64>,
) -> bool {
    let (status, summary) = match verdict {
        G11Verdict::Proven(rate) => {
            if lease.workload == WorkloadProfile::Calibration {
                let (key, now) = (lease.hardware_key.clone(), daemon.now().wall_s);
                let saved = daemon
                    .ledger(move |writer| writer.record_calibrated_rate(&key, rate, vram_mb, now))
                    .await
                    .inspect_err(|error| warn!(%error, "calibrated rate not saved"));
                if saved.is_err() {
                    return false;
                }
            }
            let summary = format!(
                "{} mCU over {} s, calibrated {} mCU/h",
                sample.delta_mcu, sample.window_s, rate.0
            );
            (GateStatus::Pass, summary)
        }
        G11Verdict::Exceeded(rate) => (
            GateStatus::Fail,
            format!(
                "burned {} mCU/h, above the planned {} mCU/h",
                rate.0, lease.rate_max_mcu_h.0
            ),
        ),
        G11Verdict::Inconclusive => {
            // A purchase of units during a lease proves nothing against an earlier pass.
            if holds_current_g11_pass(daemon, lease).await {
                let (summary, now) = (
                    format!(
                        "INCONCLUSIVE: balance rose during lease {}; preserving existing G11 pass",
                        lease.lease_id
                    ),
                    daemon.now().wall_s,
                );
                let _ = daemon
                    .ledger(move |writer| writer.record_audit(AuditSeverity::Warn, &summary, now))
                    .await
                    .inspect_err(|error| warn!(%error, "audit event not saved"));
                return false;
            }
            // The gate statuses have no "inconclusive": not passed and not failed is pending.
            (
                GateStatus::Pending,
                "INCONCLUSIVE: the balance rose during the sample".into(),
            )
        }
        G11Verdict::NotMeasurable => return false,
    };
    record_gate(
        daemon,
        lease,
        Evidence {
            gate_id: "G11",
            status,
            source: gate_source(lease),
            image_version: lease.image_version.clone(),
            valid_s: G11_VALID_S,
            summary,
        },
    )
    .await
}

// ---------------------------------------------------------------------------
// Orchestrator
// ---------------------------------------------------------------------------

/// Drives every open v4 lease. A step is safe to repeat at any time.
pub struct Orchestrator {
    daemon: DaemonHandle,
    probe_failures: HashMap<String, u32>,
    observed_at: HashMap<String, i64>,
    /// Calibration leases whose diagnostic passed in this process, with the GPU memory.
    calibration_vram: HashMap<String, Option<u64>>,
}

/// True if the daemon admitted this lease through the v4 path, which sets a deadline.
pub(crate) fn is_managed(lease: &RuntimeLeaseRecord) -> bool {
    lease.deadline_wall_s.is_some() && !lease.quarantined
}

pub(crate) fn past_deadline(lease: &RuntimeLeaseRecord, wall_s: i64, monotonic_ns: u64) -> bool {
    ultra_engine::deadline_passed(
        lease.deadline_wall_s,
        lease.deadline_monotonic_ns,
        wall_s,
        monotonic_ns,
    )
}

impl Orchestrator {
    pub fn new(daemon: DaemonHandle) -> Self {
        Self {
            daemon,
            probe_failures: HashMap::new(),
            observed_at: HashMap::new(),
            calibration_vram: HashMap::new(),
        }
    }

    async fn leases(&self) -> Vec<RuntimeLeaseRecord> {
        self.daemon
            .ledger_read(|writer| writer.runtime_leases())
            .await
            .inspect_err(|error| warn!(%error, "cannot read the leases"))
            .unwrap_or_default()
    }

    async fn lease(&self, lease_id: &str) -> Option<RuntimeLeaseRecord> {
        let id = lease_id.to_string();
        self.daemon
            .ledger_read(move |writer| writer.runtime_lease(&id))
            .await
            .ok()
    }

    pub async fn step(&mut self) {
        if self.daemon.provider().is_none() {
            return;
        }
        let leases = self.leases().await;
        // Keep account readings fresh for the leases that burn or wait to burn.
        let mut profiles = HashSet::new();
        for lease in leases.iter().filter(|l| {
            is_managed(l) && matches!(l.state, LeaseState::Starting | LeaseState::Active)
        }) {
            profiles.insert(lease.profile_id.clone());
        }
        for profile in profiles {
            let now = self.daemon.now().wall_s;
            if self
                .observed_at
                .get(&profile)
                .is_none_or(|at| now - at >= OBSERVE_SPACING_S)
            {
                self.observed_at.insert(profile.clone(), now);
                if let Err(error) = observe_profile(&self.daemon, &profile).await {
                    warn!(profile_id = %profile, %error, "account observation failed");
                }
            }
        }
        for lease in leases.iter().filter(|l| is_managed(l)) {
            // One step can take a new lease from reserved to active.
            let mut lease = lease.clone();
            for _ in 0..4 {
                if !self.advance(&lease).await {
                    break;
                }
                match self.lease(&lease.lease_id).await {
                    Some(next) => lease = next,
                    None => break,
                }
            }
        }
    }

    /// Take the next action for one lease. True if the ledger moved and another action can follow.
    async fn advance(&mut self, lease: &RuntimeLeaseRecord) -> bool {
        use LeaseState as L;
        use ProviderOpState as Op;
        if matches!(
            lease.state,
            L::ReleaseConfirmed | L::Settling | L::Released | L::Voided
        ) {
            return false;
        }
        let create_state = lease.create.as_ref().map(|c| c.state);
        // A `SENT` create that a step finds was interrupted: its answer is lost.
        if create_state == Some(Op::Sent) && lease.runtime_id.is_none() {
            return self
                .resolve(lease, CreateResolution::Ambiguous { http_status: None })
                .await;
        }
        // The stop worker owns a stopped lease.
        if lease.stop_requested_wall_s.is_some() {
            return false;
        }
        // Nothing may start, attach or retry past the deadline, also if the reaper did not tick.
        let now = self.daemon.now();
        if past_deadline(lease, now.wall_s, now.monotonic_ns) {
            self.stop(lease, "the lease passed its deadline").await;
            return false;
        }
        match (create_state, lease.runtime_id.is_some(), lease.state) {
            (None | Some(Op::Intent), false, L::Reserved | L::Starting) => {
                self.send_create(lease).await
            }
            (Some(Op::Accepted | Op::Ambiguous), false, _) => self.recover(lease).await,
            // The create made nothing and the stop is not recorded yet.
            (Some(Op::Failed), false, L::Reserved | L::Starting | L::Unknown) => {
                self.stop(lease, "the create failed").await;
                false
            }
            (_, true, L::Starting) => self.probe(lease).await,
            (_, true, L::Active) if lease.workload == WorkloadProfile::Calibration => {
                self.sample_calibration(lease).await
            }
            (_, true, L::Active) => self.watch_burn(lease).await,
            (_, true, L::Unknown) => self.reconcile(lease).await,
            _ => false,
        }
    }

    async fn resolve(&self, lease: &RuntimeLeaseRecord, resolution: CreateResolution) -> bool {
        let (id, now) = (lease.lease_id.clone(), self.daemon.now().wall_s);
        self.daemon
            .ledger(move |writer| writer.record_create_resolution(&id, &resolution, now))
            .await
            .inspect_err(|error| warn!(%error, "create resolution not saved"))
            .is_ok()
    }

    async fn stop(&self, lease: &RuntimeLeaseRecord, reason: &str) -> bool {
        warn!(lease_id = %lease.lease_id, reason, "stopping the runtime");
        self.daemon
            .stop_leases(
                format!("orchestrator:{}", lease.lease_id),
                vec![lease.lease_id.clone()],
                reason.to_string(),
            )
            .await
            .inspect_err(|error| warn!(%error, "stop not recorded"))
            .is_ok()
    }

    async fn session_for(&self, lease: &RuntimeLeaseRecord) -> Option<Arc<VerifiedSession>> {
        let provider = self.daemon.provider()?;
        let account = self.daemon.account(&lease.profile_id).await?;
        provider
            .session(&account, lease.verified_subject_id.as_deref())
            .await
            .inspect_err(|error| {
                warn!(profile_id = %lease.profile_id, %error, "no provider session");
            })
            .ok()
    }

    async fn send_create(&mut self, lease: &RuntimeLeaseRecord) -> bool {
        // Get the session first: without one, nothing may be marked as sent.
        let Some(session) = self.session_for(lease).await else {
            return false;
        };
        let Some(spec) = HardwareSpecKey::parse_canonical(&lease.hardware_key) else {
            return false;
        };
        if lease.workload == WorkloadProfile::Calibration
            && self.approved_program(lease).await.is_none()
        {
            return false;
        }
        if lease.create.is_none() {
            let (request_id, runtime_id) = (
                Uuid::new_v4().to_string(),
                format!("uc-{}", Uuid::new_v4().simple()),
            );
            let (id, now) = (lease.lease_id.clone(), self.daemon.now().wall_s);
            let intent = self
                .daemon
                .ledger(move |writer| {
                    writer.record_provider_operation(&ProviderOperationRecord {
                        lease_id: &id,
                        op_kind: ProviderOpKind::Create,
                        request_id: &request_id,
                        runtime_id: &runtime_id,
                        operation_name: None,
                        state: ProviderOpState::Intent,
                        http_status: None,
                        wall_s: now,
                    })
                })
                .await;
            if let Err(error) = intent {
                warn!(%error, "create intent not saved");
                return false;
            }
        }
        let (id, daemon) = (lease.lease_id.clone(), self.daemon.clone());
        let sent = self
            .daemon
            .ledger(move |writer| {
                // Sampled on the writer thread: the session and the intent took time.
                let now = daemon.now();
                match writer.begin_create_send(&id, now.wall_s, now.monotonic_ns)? {
                    CreateSend::Send => writer.runtime_lease(&id).map(Some),
                    CreateSend::PastDeadline => Ok(None),
                }
            })
            .await;
        match sent {
            Ok(Some(lease)) => self.create_request(&lease, &session, spec, true).await,
            Ok(None) => {
                warn!(lease_id = %lease.lease_id, "past its deadline: nothing was sent");
                false
            }
            Err(error) => {
                // A stop arrived between the read and here. Nothing goes out.
                info!(%error, "create cancelled before it was sent");
                false
            }
        }
    }

    /// The hash of the diagnostic that the person approved for this calibration. `None` refuses
    /// each create and each run; a lease whose approval does not fit is stopped.
    async fn approved_program(&self, lease: &RuntimeLeaseRecord) -> Option<String> {
        let approval = match &lease.approval_id {
            Some(id) => {
                let id = id.clone();
                self.daemon
                    .ledger_read(move |writer| writer.approval_record(&id))
                    .await
                    .inspect_err(|error| warn!(%error, "cannot read the approval"))
                    // Nothing is proven either way: try again at the next step.
                    .ok()?
            }
            None => None,
        };
        let program = approval
            .filter(|a| {
                a.kind == ApprovalKind::Calibration
                    && a.profile_id == lease.profile_id
                    && Some(&a.verified_subject_id) == lease.verified_subject_id.as_ref()
                    && a.owner_id == lease.owner_id
                    && a.hardware_key == lease.hardware_key
                    && a.workload == lease.workload
                    && a.revoked_wall_s.is_none()
                    && a.consumed_by_lease_id
                        .as_ref()
                        .is_none_or(|by| *by == lease.lease_id)
            })
            .and_then(|a| a.diagnostic_sha256)
            .filter(|sha| *sha == canonical_c1_diagnostic_sha256());
        if program.is_none() {
            self.stop(
                lease,
                "no approval for this lease and the diagnostic of this build",
            )
            .await;
        }
        program
    }

    /// Send the create request of `lease` and record the answer.
    async fn create_request(
        &mut self,
        lease: &RuntimeLeaseRecord,
        session: &VerifiedSession,
        spec: HardwareSpecKey,
        first: bool,
    ) -> bool {
        let (Some(provider), Some(create)) = (self.daemon.provider(), lease.create.as_ref()) else {
            return false;
        };
        let Ok(request_id) = Uuid::parse_str(&create.request_id) else {
            return false;
        };
        let request = CreateRequest {
            request_id,
            runtime_id: create.runtime_id.clone(),
            spec,
        };
        let outcome = provider.provisioner.create_runtime(session, &request).await;
        let ambiguous = |http_status| CreateResolution::Ambiguous { http_status };
        match outcome {
            // `Err` means that nothing left this Mac.
            Err(error) => {
                warn!(%error, "create request was not sent");
                if first {
                    self.refuse(lease, None).await
                } else {
                    false
                }
            }
            Ok(CreateOutcome::DefiniteNonCreatingRefusal { status, reason }) => {
                warn!(status, %reason, "the provider refused the create");
                if first {
                    self.refuse(lease, Some(status)).await
                } else {
                    // An earlier attempt of the same request can still have created it.
                    self.resolve(lease, ambiguous(Some(status))).await
                }
            }
            Ok(CreateOutcome::Ambiguous {
                reason,
                http_status,
                rpc_status,
            }) => {
                // A `429 RESOURCE_EXHAUSTED` is the synchronous capacity answer of the API. It
                // counts as a refusal if the runtime is also absent by name and from the list.
                // Each other `429` proves nothing, and a list can lag behind a create, so one
                // empty list never voids it.
                let no_capacity = first
                    && http_status == Some(429)
                    && rpc_status.as_deref() == Some("RESOURCE_EXHAUSTED");
                if no_capacity {
                    let name = format!("runtimes/{}", request.runtime_id);
                    if sight(&provider, session, &name).await == Sighting::Absent {
                        return self.refuse(lease, Some(429)).await;
                    }
                }
                warn!(%reason, "the create result is unknown");
                self.resolve(lease, ambiguous(None)).await;
                false
            }
            Ok(CreateOutcome::OperationStarted { operation_name, .. }) => {
                let resolution = CreateResolution::Accepted {
                    operation_name: Some(operation_name),
                };
                self.resolve(lease, resolution).await
            }
            Ok(CreateOutcome::AlreadyExists) => {
                let resolution = CreateResolution::Accepted {
                    operation_name: None,
                };
                self.resolve(lease, resolution).await
            }
            Ok(CreateOutcome::ImmediateRuntime(runtime)) => {
                let resolution = CreateResolution::Accepted {
                    operation_name: None,
                };
                self.resolve(lease, resolution).await && self.observed(lease, runtime).await
            }
        }
    }

    async fn refuse(&self, lease: &RuntimeLeaseRecord, http_status: Option<u16>) -> bool {
        let (id, now) = (lease.lease_id.clone(), self.daemon.now().wall_s);
        self.daemon
            .ledger(move |writer| writer.record_create_refusal(&id, http_status, now))
            .await
            .inspect_err(|error| warn!(%error, "create refusal not saved"))
            .is_ok()
    }

    async fn observed(&self, lease: &RuntimeLeaseRecord, runtime: RuntimeResource) -> bool {
        record_sighting(&self.daemon, lease, runtime).await
    }

    /// The create left the Mac and no runtime was seen yet.
    async fn recover(&mut self, lease: &RuntimeLeaseRecord) -> bool {
        let (Some(provider), Some(create), Some(name)) = (
            self.daemon.provider(),
            lease.create.clone(),
            lease.runtime_name(),
        ) else {
            return false;
        };
        let Some(session) = self.session_for(lease).await else {
            return false;
        };
        let sighting = sight(&provider, &session, &name).await;
        if let Sighting::Present(runtime) = sighting {
            return self.observed(lease, runtime).await;
        }
        let now = self.daemon.now().wall_s;
        let quiet = now - create.updated_wall_s >= ultra_store::OPERATOR_QUIET_PERIOD_S;
        if create.state == ProviderOpState::Accepted {
            if let Some(operation) = &create.operation_name {
                match provider
                    .provisioner
                    .poll_operation(&session, operation)
                    .await
                {
                    Ok(OperationState::Succeeded(Some(runtime))) => {
                        return self.observed(lease, runtime).await;
                    }
                    Ok(OperationState::Failed { code }) => {
                        warn!(code, "the create operation failed");
                        if code != RPC_RESOURCE_EXHAUSTED {
                            return self
                                .resolve(lease, CreateResolution::Ambiguous { http_status: None })
                                .await;
                        }
                        // No capacity, so no runtime. With its absence also confirmed, nothing
                        // is sent again and the stop path releases the lease.
                        if sighting != Sighting::Absent
                            || !self.resolve(lease, CreateResolution::NoCapacity).await
                        {
                            return false;
                        }
                        self.stop(lease, "the provider had no capacity").await;
                        return false;
                    }
                    Ok(_) | Err(_) => {}
                }
            }
            // An accepted create that shows nothing for a long time needs the same proof of
            // absence as an ambiguous one.
            if quiet && sighting == Sighting::Absent {
                return self
                    .resolve(lease, CreateResolution::Ambiguous { http_status: None })
                    .await;
            }
            return false;
        }
        // Send the same request again while the provider can still match it.
        if now - create.created_wall_s <= CREATE_RETRY_WINDOW_S
            && create.http_status.is_none()
            && now - create.updated_wall_s >= CREATE_RETRY_SPACING_S
        {
            let Some(spec) = HardwareSpecKey::parse_canonical(&lease.hardware_key) else {
                return false;
            };
            if lease.workload == WorkloadProfile::Calibration
                && self.approved_program(lease).await.is_none()
            {
                return false;
            }
            let (id, daemon) = (lease.lease_id.clone(), self.daemon.clone());
            let retry = self
                .daemon
                .ledger(move |writer| {
                    let now = daemon.now();
                    match writer.record_create_retry(&id, now.wall_s, now.monotonic_ns)? {
                        CreateSend::Send => writer.runtime_lease(&id).map(Some),
                        CreateSend::PastDeadline => Ok(None),
                    }
                })
                .await;
            return match retry {
                Ok(Some(lease)) => self.create_request(&lease, &session, spec, false).await,
                Ok(None) => {
                    self.stop(lease, "the lease passed its deadline").await;
                    false
                }
                Err(_) => false,
            };
        }
        if sighting == Sighting::Absent {
            record_absence(&self.daemon, lease).await;
        }
        false
    }

    /// Run the fixed diagnostic after create and before anything can attach (gate G4).
    async fn probe(&mut self, lease: &RuntimeLeaseRecord) -> bool {
        let (Some(provider), Some(name)) = (self.daemon.provider(), lease.runtime_name()) else {
            return false;
        };
        let Some(session) = self.session_for(lease).await else {
            return false;
        };
        let calibration = lease.workload == WorkloadProfile::Calibration;
        // A calibration runs the program that the person approved, and no other.
        let program = if calibration {
            match self.approved_program(lease).await {
                Some(program) => program,
                None => return false,
            }
        } else {
            canonical_c1_diagnostic_sha256()
        };
        let result = CalibrationExecutor::new(&provider.attacher)
            .run(&session, &name, &program)
            .await;
        let report: CalibrationDiagnosticReport = match result {
            Ok(report) => report,
            // The diagnostic ran. The runtime deletion removes a kernel that stayed.
            Err(CalibrationError::KernelCleanup { report, source }) => {
                warn!(%source, "the diagnostic kernel was not deleted");
                *report
            }
            Err(error) => return self.probe_failed(lease, &error.to_string()).await,
        };
        let image = report
            .runtime_version
            .clone()
            .or_else(|| lease.image_version.clone())
            .filter(|v| !v.is_empty());
        let gate = evaluate_attach_g4(report.g4_passed, image.as_deref());
        if image.is_none() {
            return self
                .probe_failed(lease, "the image version is unknown")
                .await;
        }
        let source = gate_source(lease);
        let recorded = record_gate(
            &self.daemon,
            lease,
            Evidence {
                gate_id: "G4",
                status: if gate.is_ok() {
                    GateStatus::Pass
                } else {
                    GateStatus::Fail
                },
                source,
                image_version: image.clone(),
                valid_s: G4_VALID_S,
                summary: format!(
                    "{} listening socket(s), loopback only: {}",
                    report.tcp_listeners.len(),
                    report.g4_passed
                ),
            },
        )
        .await;
        if !recorded {
            return false;
        }
        if gate.is_err() {
            return self.stop(lease, "G4 failed: a socket is reachable").await;
        }
        if calibration {
            self.calibration_vram
                .insert(lease.lease_id.clone(), report.vram_mb);
        }
        self.probe_failures.remove(&lease.lease_id);
        self.activate(lease, image).await
    }

    /// `ACTIVE`, with the image that G4 verified, in one transaction.
    async fn activate(&self, lease: &RuntimeLeaseRecord, image: Option<String>) -> bool {
        let (id, now) = (lease.lease_id.clone(), self.daemon.now().wall_s);
        self.daemon
            .ledger(move |writer| writer.mark_runtime_active(&id, image.as_deref(), now))
            .await
            .inspect_err(|error| warn!(%error, "lease did not become active"))
            .is_ok()
    }

    async fn probe_failed(&mut self, lease: &RuntimeLeaseRecord, why: &str) -> bool {
        let failures = self
            .probe_failures
            .entry(lease.lease_id.clone())
            .or_insert(0);
        *failures += 1;
        warn!(lease_id = %lease.lease_id, why, failures = *failures, "pre-attach probe failed");
        if *failures >= MAX_PROBE_FAILURES {
            return self
                .stop(lease, "the pre-attach probe did not complete")
                .await;
        }
        false
    }

    /// The other open leases of the same account. They share its balance change.
    async fn other_leases(&self, lease: &RuntimeLeaseRecord) -> Vec<RuntimeLeaseRecord> {
        self.leases()
            .await
            .into_iter()
            .filter(|other| {
                other.lease_id != lease.lease_id
                    && other.verified_subject_id == lease.verified_subject_id
            })
            .collect()
    }

    /// True if a reading since the first sighting shows a second runtime, or a rate above the
    /// cap that the calibration reserved for.
    async fn runs_away(&self, lease: &RuntimeLeaseRecord, from: i64, now: i64) -> bool {
        let Some(subject) = lease.verified_subject_id.clone() else {
            return false;
        };
        let (profile, cap) = (lease.profile_id.clone(), lease.rate_max_mcu_h);
        self.daemon
            .ledger_read(move |writer| writer.verified_readings(&profile, &subject, from, now))
            .await
            .is_ok_and(|readings| readings.iter().any(|r| is_shared(r) || r.rate_mcu_h > cap))
    }

    /// End a calibration as soon as its sample shows the burn rate, or at once if it runs away.
    async fn sample_calibration(&mut self, lease: &RuntimeLeaseRecord) -> bool {
        let Some(from) = lease.runtime_first_seen_wall_s else {
            return false;
        };
        let now = self.daemon.now().wall_s;
        if self.runs_away(lease, from, now).await {
            return self.stop(lease, "the calibration runs away").await;
        }
        if now - from < CALIBRATION_SAMPLE_S || !self.other_leases(lease).await.is_empty() {
            return false;
        }
        let Some(sample) = measure_burn(&self.daemon, lease, now).await else {
            return false;
        };
        // The settlement records the other results, one time.
        let verdict = g11_verdict(lease, &sample);
        if !matches!(verdict, G11Verdict::Proven(_)) {
            return false;
        }
        let vram = self
            .calibration_vram
            .get(&lease.lease_id)
            .copied()
            .flatten();
        if !record_g11(&self.daemon, lease, &sample, verdict, vram).await {
            return false;
        }
        self.stop(lease, "calibration sample complete").await
    }

    /// Stop a production runtime that burns faster than the rate that its lease reserved for.
    async fn watch_burn(&mut self, lease: &RuntimeLeaseRecord) -> bool {
        let others = self.other_leases(lease).await;
        let running: Vec<&RuntimeLeaseRecord> = others
            .iter()
            .filter(|other| {
                !matches!(
                    other.state,
                    LeaseState::ReleaseConfirmed | LeaseState::Settling
                )
            })
            .collect();
        // Another runtime adds to the live rate, so no rate then belongs to this lease alone.
        if !running.is_empty() {
            return self.watch_shared_burn(lease, &running).await;
        }
        let now = self.daemon.now().wall_s;
        let Some(mut sample) = measure_burn(&self.daemon, lease, now).await else {
            return false;
        };
        // A settling lease has no runtime, but its late charges still move the balance. Only
        // the live rate counts then.
        if !others.is_empty() {
            sample.delta_mcu = 0;
        }
        let verdict = g11_verdict(lease, &sample);
        if !matches!(verdict, G11Verdict::Exceeded(_)) {
            return false;
        }
        // Stop first: the record of the failure must not delay it.
        let stopped = self
            .stop(lease, "the runtime burns faster than its plan")
            .await;
        record_g11(&self.daemon, lease, &sample, verdict, None).await;
        stopped
    }

    /// With other runtimes of Cockpit on the account, only the sum of the planned rates is a
    /// limit. A reading that shows more runtimes than the open leases proves nothing.
    async fn watch_shared_burn(
        &self,
        lease: &RuntimeLeaseRecord,
        running: &[&RuntimeLeaseRecord],
    ) -> bool {
        let (Some(from), Some(subject)) = (
            lease.runtime_first_seen_wall_s,
            lease.verified_subject_id.clone(),
        ) else {
            return false;
        };
        let planned = running.iter().fold(lease.rate_max_mcu_h.0, |sum, other| {
            sum.saturating_add(other.rate_max_mcu_h.0)
        });
        let own = u32::try_from(running.len() + 1).unwrap_or(u32::MAX);
        let (profile, now) = (lease.profile_id.clone(), self.daemon.now().wall_s);
        let above = self
            .daemon
            .ledger_read(move |writer| writer.verified_readings(&profile, &subject, from, now))
            .await
            .is_ok_and(|readings| {
                readings.last().is_some_and(|r| {
                    r.active_assignments <= own
                        && r.runtimes_listed_count.is_none_or(|n| n <= own)
                        && r.rate_mcu_h.0 > planned
                })
            });
        above
            && self
                .stop(
                    lease,
                    "the runtimes of this account burn faster than their plans",
                )
                .await
    }

    /// A sleep or restart hid the runtime. Read it again before anything else.
    async fn reconcile(&mut self, lease: &RuntimeLeaseRecord) -> bool {
        let (Some(provider), Some(name)) = (self.daemon.provider(), lease.runtime_name()) else {
            return false;
        };
        let Some(session) = self.session_for(lease).await else {
            return false;
        };
        match sight(&provider, &session, &name).await {
            Sighting::Unknown => false,
            // The stop path proves the absence and starts the settlement.
            Sighting::Absent => self.stop(lease, "the runtime is gone").await,
            Sighting::Present(_) if lease.sleep_policy == SleepPolicy::StopOnSleep => {
                self.stop(lease, "the Mac slept and this lease stops on sleep")
                    .await
            }
            Sighting::Present(runtime) => self.resume(lease, runtime).await,
        }
    }

    /// Take a runtime that kept running over a sleep back into use. It becomes active only with
    /// a G4 pass of this lease for the image that it has now; else G4 runs first.
    async fn resume(&mut self, lease: &RuntimeLeaseRecord, runtime: RuntimeResource) -> bool {
        let wrong_device = runtime.spec.canonical_key() != lease.hardware_key;
        let image = runtime
            .version
            .clone()
            .filter(|v| !v.is_empty())
            .or_else(|| lease.image_version.clone());
        // This stops a runtime with other hardware.
        if !record_sighting(&self.daemon, lease, runtime).await || wrong_device {
            return false;
        }
        let Some(lease) = self.lease(&lease.lease_id).await else {
            return false;
        };
        if let Some(image) = image {
            let (id, version, now) = (
                lease.lease_id.clone(),
                image.clone(),
                self.daemon.now().wall_s,
            );
            let passed = self
                .daemon
                .ledger_read(move |writer| writer.lease_passed_g4(&id, &version, now))
                .await
                .unwrap_or(false);
            if passed {
                return self.activate(&lease, Some(image)).await;
            }
        }
        self.probe(&lease).await
    }
}

/// Bind a sighted runtime to its lease. A runtime with other hardware than the lease asked for is
/// stopped at once.
pub(crate) async fn record_sighting(
    daemon: &DaemonHandle,
    lease: &RuntimeLeaseRecord,
    runtime: RuntimeResource,
) -> bool {
    let Some(runtime_id) = runtime.name.strip_prefix("runtimes/") else {
        return false;
    };
    let observed = ObservedRuntime {
        runtime_id: runtime_id.to_string(),
        hardware_key: runtime.spec.canonical_key(),
        image_version: runtime.version,
        wall_s: daemon.now().wall_s,
    };
    let wrong_device = observed.hardware_key != lease.hardware_key;
    let id = lease.lease_id.clone();
    let saved = daemon
        .ledger(move |writer| writer.record_runtime_observed(&id, &observed))
        .await
        .inspect_err(|error| warn!(%error, "sighting not saved"))
        .is_ok();
    if wrong_device && lease.stop_requested_wall_s.is_none() {
        warn!(lease_id = %lease.lease_id, "the runtime has other hardware; stopping it");
        if let Err(error) = daemon
            .stop_leases(
                format!("wrong-device:{}", lease.lease_id),
                vec![lease.lease_id.clone()],
                "the runtime has other hardware than the lease".into(),
            )
            .await
        {
            warn!(%error, "stop not recorded");
        }
    }
    saved
}

/// Count one proof of absence, at most one in each [`ABSENT_CHECK_SPACING_S`].
pub(crate) async fn record_absence(daemon: &DaemonHandle, lease: &RuntimeLeaseRecord) {
    let now = daemon.now().wall_s;
    if lease
        .last_absent_check_wall_s
        .is_some_and(|at| now - at < ABSENT_CHECK_SPACING_S)
    {
        return;
    }
    let id = lease.lease_id.clone();
    if let Err(error) = daemon
        .ledger(move |writer| writer.record_runtime_absent_check(&id, now))
        .await
    {
        warn!(%error, "absence check not saved");
    }
}

pub async fn run_orchestrator_loop(daemon: DaemonHandle, mut shutdown: watch::Receiver<bool>) {
    let notify = daemon.orchestrator_notifier();
    let mut orchestrator = Orchestrator::new(daemon);
    let mut interval = tokio::time::interval(LOOP_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = notify.notified() => {}
            _ = interval.tick() => {}
        }
        // A step that shutdown cuts off is recovered from the ledger at the next start.
        tokio::select! {
            _ = shutdown.changed() => break,
            () = orchestrator.step() => {}
        }
    }
    info!("orchestrator shutting down cleanly");
}
