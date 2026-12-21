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
    ColabIssue, ColabStage, DEFAULT_PROFILE_ID, ExternalRuntime, G3_IDLE_CUTOFF_JOB_LABEL,
    GateStatus,
};
use ultra_domain::{
    G11Sample, G11Verdict, HardwareSpecKey, LeaseState, MilliCu, SleepPolicy, WorkloadProfile,
    evaluate_attach_g4, evaluate_g11_sample,
};
use ultra_provider::{
    AccountCheck, AuthError, AuthSource, CalibrationDiagnosticReport, CalibrationError,
    CalibrationExecutor, CalibrationProgram, ColabAttacher, ColabObserver, ColabProvisioner,
    ColabTerminator, CreateOutcome, CreateRequest, DEFAULT_PINNED_RUNTIME_VERSION, EndpointConfig,
    G2SignalReport, KeychainReader, Observer, OperationState, ProfileAuth, ProviderError,
    Provisioner, ProxyCheckOutcome, RuntimeResource, SessionManager, VerifiedSession,
    canonical_c1_diagnostic_sha256,
};
use ultra_store::{
    AuditSeverity, CreateResolution, CreateSend, GATE_POLICY_REV, GateEvidenceRecord, LedgerWriter,
    ObservedRuntime, ProfileReconcile, ProviderOpKind, ProviderOpState, ProviderOperationRecord,
    RuntimeLeaseRecord, StoreError, TrustedGateSource, VerifiedColabReading, evidence_hash,
    lease_gate_detail,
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
/// Cold-boot grace window after a runtime is first sighted during which transient Jupyter proxy
/// readiness errors (`GET /api/kernels`) wait without counting against `MAX_PROBE_FAILURES`.
/// Google Colab's Runtime Version FAQ notes pinned past runtime versions can take 2–3 minutes.
pub const PROBE_WARMUP_WINDOW_S: i64 = 240;
/// Shortest spacing between two readiness checks during cold-boot warmup.
const PROBE_WARMUP_SPACING_S: i64 = 10;
/// `google.rpc.Code.RESOURCE_EXHAUSTED`: the create operation found no capacity.
const RPC_RESOURCE_EXHAUSTED: i32 = 8;
pub use ultra_store::G1_VALID_S;
pub const G2_VALID_S: i64 = 30 * 86_400;
pub const G3_VALID_S: i64 = 30 * 86_400;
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

/// What the named operation of an `ACCEPTED` create says now.
pub(crate) enum PolledCreate {
    Created(RuntimeResource),
    /// The provider still works on it, so its result is not unknown, however long it takes.
    Pending,
    /// It failed for lack of capacity, so it made no runtime.
    NoCapacity,
    /// It failed for another reason, which does not say whether a runtime exists.
    Failed,
    /// No operation name, no answer, or a success without its runtime.
    Unsettled,
}

pub(crate) async fn poll_create(
    provider: &ProviderRuntime,
    session: &VerifiedSession,
    operation: Option<&str>,
) -> PolledCreate {
    let Some(operation) = operation else {
        return PolledCreate::Unsettled;
    };
    match provider
        .provisioner
        .poll_operation(session, operation)
        .await
    {
        Ok(OperationState::Succeeded(Some(runtime))) => PolledCreate::Created(runtime),
        Ok(OperationState::Pending) => PolledCreate::Pending,
        Ok(OperationState::Failed { code }) => {
            warn!(code, "the create operation failed");
            if code == RPC_RESOURCE_EXHAUSTED {
                PolledCreate::NoCapacity
            } else {
                PolledCreate::Failed
            }
        }
        Ok(OperationState::Succeeded(None)) | Err(_) => PolledCreate::Unsettled,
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
            runtimes: account.runtime_inventory.as_ref().ok().map(|list| {
                list.iter()
                    .map(|runtime| ExternalRuntime {
                        name: runtime.name.clone(),
                        hardware: hardware_label(&runtime.spec),
                    })
                    .collect()
            }),
            runtimes_error: account.runtime_inventory.as_ref().err().map(provider_issue),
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
/// eligibility, runtimes that no lease asked for and removed runtimes that appeared again. All of
/// it commits together. Reads of one profile run one after another.
///
/// A failed read is recorded as a failed check. The scheduled account check also uses this, so
/// it runs with and without an open lease.
pub async fn observe_profile(daemon: &DaemonHandle, profile_id: &str) -> Result<(), String> {
    match record_account_read(daemon, profile_id).await? {
        None => Ok(()),
        Some(issue) => Err(format!("The account check failed: {issue:?}")),
    }
}

/// [`observe_profile`] that keeps its two failures apart. `Ok` says that the read is stored as
/// the newest check, with its issue if it failed. `Err` says that nothing new is stored, so the
/// newest check in the ledger is older than this read.
pub(crate) async fn record_account_read(
    daemon: &DaemonHandle,
    profile_id: &str,
) -> Result<Option<ColabIssue>, String> {
    let provider = daemon
        .provider()
        .ok_or_else(|| "Provider access is disabled.".to_string())?;
    let _turn = daemon.observation_turn(profile_id).await;
    let account = daemon
        .account(profile_id)
        .await
        .ok_or_else(|| format!("Unknown account profile: {profile_id}"))?;
    // A removal that is confirmed after this count can be newer than the inventory. Without the
    // count, no request goes out.
    let read_removal_seq = daemon.current_removal_seq().await?;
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
    let reconcile = read.ok().map(|read| ProfileReconcile {
        verified_subject_id: read.verified_subject_id,
        verified_email_hash: read.verified_email_hash,
        specs: read
            .runtime_specs
            .ok()
            .map(|specs| specs.into_iter().map(|s| (s.key, s.eligible)).collect()),
        runtimes: read
            .runtime_inventory
            .unwrap_or_default()
            .iter()
            .filter_map(|runtime| {
                let id = runtime.name.strip_prefix("runtimes/")?;
                Some((id.to_string(), runtime.spec.canonical_key()))
            })
            .collect(),
        read_removal_seq,
    });
    let reappeared = daemon
        .record_observation(profile_id, check, reconcile)
        .await
        .ok_or_else(|| "The account check could not be saved.".to_string())?;
    if reappeared {
        warn!(profile_id, "a removed runtime appeared again; deleting it");
        daemon.stop_notifier().notify_one();
    }
    Ok(failure)
}

// ---------------------------------------------------------------------------
// Burn measurement and gate evidence
// ---------------------------------------------------------------------------

/// The live rate of such a reading belongs to more than one runtime.
fn is_shared(reading: &VerifiedColabReading) -> bool {
    reading.active_assignments > 1 || reading.runtimes_listed_count().is_some_and(|n| n > 1)
}

/// The burn of one lease in the verified readings.
pub(crate) struct Burn {
    pub sample: G11Sample,
    /// A reading from while the runtime was up lists it. Without one, nothing shows that the
    /// use of the account came from this runtime, so it can prove no rate.
    listed: bool,
    /// A reading since the first sighting shows an assignment but does not list this runtime, so
    /// the balance change can hold the use of another one.
    unowned: bool,
}

/// The burn of one lease from the verified readings up to `to_wall_s`.
///
/// `None` without a sighted runtime and a reading from before its first sighting. The time that
/// the provider needed to create the runtime does not count as active time. After a late first
/// sighting the balance change can hold use from before it, so it covers that time too.
pub(crate) async fn measure_burn(
    daemon: &DaemonHandle,
    lease: &RuntimeLeaseRecord,
    to_wall_s: i64,
) -> Option<Burn> {
    let subject = lease.verified_subject_id.clone()?;
    // An absence check also writes a first-seen time, so ask for the runtime itself.
    lease.runtime_id.as_ref()?;
    let name = lease.runtime_name()?;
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
    // The balance belongs to the account, so the readings before and after the runtime count
    // for the change. A rate counts only from a reading that itself lists this runtime.
    let own: Vec<&VerifiedColabReading> = window
        .iter()
        .filter(|r| r.checked_wall_s >= from && r.checked_wall_s <= active_to)
        .filter(|r| r.lists(&name))
        .collect();
    Some(Burn {
        listed: !own.is_empty(),
        unowned: window.iter().any(|r| {
            r.checked_wall_s >= from && r.active_assignments > 0 && !r.lists(&name)
        }),
        sample: G11Sample {
            active_s: seconds(from, active_to),
            window_s: seconds(window_from, window_to),
            delta_mcu: first.balance_mcu.0 - latest.balance_mcu.0,
            live_rate_max_mcu_h: own
                .iter()
                .filter(|r| !is_shared(r))
                .map(|r| r.rate_mcu_h)
                .max()
                .unwrap_or(MilliCu::ZERO),
            external_activity: window
                .iter()
                .any(|r| is_shared(r) || r.lists_another(&name)),
            balance_increased: window
                .windows(2)
                .any(|pair| pair[1].balance_mcu > pair[0].balance_mcu),
        },
    })
}

/// The one G11 rule for the burn of this lease: a production lease has a planned maximum rate.
pub(crate) fn g11_verdict(lease: &RuntimeLeaseRecord, burn: &Burn) -> G11Verdict {
    let planned = (lease.workload != WorkloadProfile::Calibration).then_some(lease.rate_max_mcu_h);
    match evaluate_g11_sample(&burn.sample, planned) {
        // A balance change can still show a rate above the plan, but it proves none.
        G11Verdict::Proven(_) if !burn.listed => G11Verdict::NotMeasurable,
        // Without proof that this runtime owned the balance change, only a listed live rate
        // above the plan can blame G11.
        G11Verdict::Exceeded(rate)
            if (!burn.listed || burn.unowned) && rate > burn.sample.live_rate_max_mcu_h =>
        {
            if planned.is_some_and(|plan| burn.sample.live_rate_max_mcu_h > plan) {
                G11Verdict::Exceeded(burn.sample.live_rate_max_mcu_h)
            } else {
                G11Verdict::NotMeasurable
            }
        }
        verdict => verdict,
    }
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

/// One gate result of a lease with all that the ledger stores beside it.
pub(crate) struct LeaseGateRow {
    evidence: Evidence,
    profile_id: String,
    hardware_key: String,
    verified_subject_id: String,
    detail: String,
    hash: String,
    wall_s: i64,
}

impl LeaseGateRow {
    /// `None` for a lease without a verified subject, which no gate result can name.
    fn new(lease: &RuntimeLeaseRecord, evidence: Evidence, wall_s: i64) -> Option<Self> {
        let subject = lease.verified_subject_id.clone()?;
        let hash = evidence_hash(&[
            evidence.gate_id,
            evidence.status.as_str(),
            &subject,
            &lease.hardware_key,
            evidence.image_version.as_deref().unwrap_or(""),
            &lease.lease_id,
            &evidence.summary,
        ]);
        Some(Self {
            evidence,
            profile_id: lease.profile_id.clone(),
            hardware_key: lease.hardware_key.clone(),
            verified_subject_id: subject,
            detail: lease_gate_detail(&lease.lease_id),
            hash,
            wall_s,
        })
    }

    pub(crate) fn record(&self) -> GateEvidenceRecord<'_> {
        GateEvidenceRecord {
            profile_id: &self.profile_id,
            gate_id: self.evidence.gate_id,
            status: self.evidence.status,
            tail_s_unlocked: None,
            evidence_summary: &self.evidence.summary,
            detail: &self.detail,
            verified_wall_s: self.wall_s,
            verified_subject_id: &self.verified_subject_id,
            hardware_key: Some(&self.hardware_key),
            image_version: self.evidence.image_version.as_deref(),
            policy_rev: GATE_POLICY_REV,
            expires_wall_s: Some(self.wall_s + self.evidence.valid_s),
            evidence_hash: &self.hash,
            source: self.evidence.source,
        }
    }
}

pub(crate) async fn record_gate(
    daemon: &DaemonHandle,
    lease: &RuntimeLeaseRecord,
    evidence: Evidence,
) -> bool {
    let gate_id = evidence.gate_id;
    let Some(row) = LeaseGateRow::new(lease, evidence, daemon.now().wall_s) else {
        return false;
    };
    daemon
        .ledger(move |writer| writer.record_gate_evidence_v6(&row.record()))
        .await
        .inspect_err(|error| warn!(gate = gate_id, %error, "gate evidence not saved"))
        .is_ok()
}

/// What a G11 failure says about a rate above the plan of the lease.
fn exceeded_summary(lease: &RuntimeLeaseRecord, rate: MilliCu) -> String {
    format!(
        "burned {} mCU/h, above the planned {} mCU/h",
        rate.0, lease.rate_max_mcu_h.0
    )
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
        G11Verdict::Exceeded(rate) => (GateStatus::Fail, exceeded_summary(lease, rate)),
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
    probe_ready: HashSet<String>,
    warmup_checked_at: HashMap<String, i64>,
    observed_at: HashMap<String, i64>,
    /// Calibration leases whose diagnostic passed in this process, with the GPU memory.
    calibration_vram: HashMap<String, Option<u64>>,
    /// Wall time when a zero-attach G3 idle-cutoff lease became active.
    g3_idle_started_at: HashMap<String, i64>,
    /// Wall time of the first confirmed absence for a G3 idle-cutoff lease.
    g3_absent_first_wall_s: HashMap<String, i64>,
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
            probe_ready: HashSet::new(),
            warmup_checked_at: HashMap::new(),
            observed_at: HashMap::new(),
            calibration_vram: HashMap::new(),
            g3_idle_started_at: HashMap::new(),
            g3_absent_first_wall_s: HashMap::new(),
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
        let active_ids: HashSet<&str> = leases
            .iter()
            .filter(|l| {
                is_managed(l)
                    && !matches!(
                        l.state,
                        LeaseState::ReleaseConfirmed
                            | LeaseState::Settling
                            | LeaseState::Released
                            | LeaseState::Voided
                    )
            })
            .map(|l| l.lease_id.as_str())
            .collect();
        self.probe_failures
            .retain(|id, _| active_ids.contains(id.as_str()));
        self.probe_ready
            .retain(|id| active_ids.contains(id.as_str()));
        self.warmup_checked_at
            .retain(|id, _| active_ids.contains(id.as_str()));
        self.calibration_vram
            .retain(|id, _| active_ids.contains(id.as_str()));
        self.g3_idle_started_at
            .retain(|id, _| active_ids.contains(id.as_str()));
        self.g3_absent_first_wall_s
            .retain(|id, _| active_ids.contains(id.as_str()));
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
            // An earlier lane of this step can have stopped this one, so read it again.
            let Some(mut lease) = self.lease(&lease.lease_id).await else {
                continue;
            };
            // One step can take a new lease from reserved to active.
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
            record_g3_deadline_failure(&self.daemon, lease).await;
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

    /// Stop a lease that burns above its rate, and record that G11 failure in the same
    /// transaction: a shutdown cannot keep one without the other. If the ledger refuses that
    /// transaction, stop without the failure and hold new admissions until a person reconciles.
    async fn stop_for_rate(&self, lease: &RuntimeLeaseRecord, rate: MilliCu, reason: &str) -> bool {
        let Some(failure) = LeaseGateRow::new(
            lease,
            Evidence {
                gate_id: "G11",
                status: GateStatus::Fail,
                source: gate_source(lease),
                image_version: lease.image_version.clone(),
                valid_s: G11_VALID_S,
                summary: exceeded_summary(lease, rate),
            },
            self.daemon.now().wall_s,
        ) else {
            return self.stop(lease, reason).await;
        };
        let id = &lease.lease_id;
        warn!(lease_id = %id, reason, "stopping the runtime");
        let Err(error) = self
            .daemon
            .stop_leases_with_gate_failure(
                format!("runaway:{id}"),
                vec![id.clone()],
                reason.to_string(),
                failure,
            )
            .await
        else {
            return true;
        };
        warn!(%error, "the stop with its G11 failure was not recorded");
        self.daemon
            .stop_leases_needing_reconciliation(
                format!("runaway-unsaved:{id}"),
                vec![id.clone()],
                reason.to_string(),
                format!("Gate G11 failure not saved for lease {id}: {error}"),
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
        let sent = self
            .record_send(&lease.lease_id, LedgerWriter::begin_create_send)
            .await;
        match sent {
            Ok(Some((lease, removal_seq))) => {
                self.create_request(&lease, &session, spec, true, removal_seq)
                    .await
            }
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

    /// The pinned program and hash that the person approved for this calibration. `None` refuses
    /// each create and each run; a lease whose approval does not fit is stopped.
    async fn approved_program(&self, lease: &RuntimeLeaseRecord) -> Option<(CalibrationProgram, String)> {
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
            .and_then(|sha| CalibrationProgram::from_sha256(&sha).map(|p| (p, sha)));
        if program.is_none() {
            self.stop(
                lease,
                "no approval for this lease and the diagnostic of this build",
            )
            .await;
        }
        program
    }

    /// Record a create send, the first one or a repeat, and return the lease with the removal
    /// count of that record. `None` past the deadline: nothing may go out.
    async fn record_send(
        &self,
        lease_id: &str,
        record: fn(&mut LedgerWriter, &str, i64, u64) -> Result<CreateSend, StoreError>,
    ) -> Result<Option<(RuntimeLeaseRecord, i64)>, StoreError> {
        let (id, daemon) = (lease_id.to_string(), self.daemon.clone());
        self.daemon
            .ledger(move |writer| {
                // Sampled on the writer thread: the work before this took time.
                let now = daemon.now();
                match record(writer, &id, now.wall_s, now.monotonic_ns)? {
                    CreateSend::Send { removal_seq } => {
                        Ok(Some((writer.runtime_lease(&id)?, removal_seq)))
                    }
                    CreateSend::PastDeadline => Ok(None),
                }
            })
            .await
    }

    /// Send the create request of `lease` and record the answer. `read_removal_seq` comes from
    /// the send record.
    async fn create_request(
        &mut self,
        lease: &RuntimeLeaseRecord,
        session: &VerifiedSession,
        spec: HardwareSpecKey,
        first: bool,
        read_removal_seq: i64,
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
            version: DEFAULT_PINNED_RUNTIME_VERSION.to_string(),
        };
        // The send record took time. This is the last look before the request leaves, and nothing
        // may wait between it and the request.
        let now = self.daemon.now();
        if past_deadline(lease, now.wall_s, now.monotonic_ns) {
            if first {
                // Nothing was sent, so no runtime can exist.
                self.refuse(lease, None).await;
            } else {
                // An earlier attempt left the Mac.
                self.stop(lease, "the lease passed its deadline").await;
            }
            return false;
        }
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
            Ok(CreateOutcome::Ambiguous { reason, .. }) => {
                // A `429 RESOURCE_EXHAUSTED` also lands here: a list can lag behind a create,
                // so the lease keeps its reservation and the duty to remove the runtime.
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
                self.resolve(lease, resolution).await
                    && self.observed(lease, runtime, read_removal_seq).await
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

    async fn observed(
        &self,
        lease: &RuntimeLeaseRecord,
        runtime: RuntimeResource,
        read_removal_seq: i64,
    ) -> bool {
        record_sighting(&self.daemon, lease, runtime, read_removal_seq).await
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
        let Ok(read_removal_seq) = self.daemon.current_removal_seq().await else {
            return false;
        };
        let Some(session) = self.session_for(lease).await else {
            return false;
        };
        let sighting = sight(&provider, &session, &name).await;
        if let Sighting::Present(runtime) = sighting {
            return self.observed(lease, runtime, read_removal_seq).await;
        }
        let now = self.daemon.now().wall_s;
        let quiet = now - create.updated_wall_s >= ultra_store::OPERATOR_QUIET_PERIOD_S;
        if create.state == ProviderOpState::Accepted {
            match poll_create(&provider, &session, create.operation_name.as_deref()).await {
                PolledCreate::Created(runtime) => {
                    return self.observed(lease, runtime, read_removal_seq).await;
                }
                PolledCreate::Failed => {
                    return self
                        .resolve(lease, CreateResolution::Ambiguous { http_status: None })
                        .await;
                }
                PolledCreate::NoCapacity => {
                    // With its absence also confirmed, nothing is sent again and the stop path
                    // releases the lease.
                    if sighting != Sighting::Absent
                        || !self.resolve(lease, CreateResolution::NoCapacity).await
                    {
                        return false;
                    }
                    self.stop(lease, "the provider had no capacity").await;
                    return false;
                }
                // The deadline of the lease still applies.
                PolledCreate::Pending => return false,
                PolledCreate::Unsettled => {}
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
            let retry = self
                .record_send(&lease.lease_id, LedgerWriter::record_create_retry)
                .await;
            return match retry {
                Ok(Some((lease, removal_seq))) => {
                    self.create_request(&lease, &session, spec, false, removal_seq)
                        .await
                }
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
        let (program_kind, program_sha) = if calibration {
            match self.approved_program(lease).await {
                Some(program) => program,
                None => return false,
            }
        } else {
            (CalibrationProgram::C1, canonical_c1_diagnostic_sha256())
        };
        let executor = CalibrationExecutor::new(&provider.attacher);
        let ready_connection = if !self.probe_ready.contains(&lease.lease_id) {
            let now = self.daemon.now().wall_s;
            let started_at = lease.runtime_first_seen_wall_s.unwrap_or(lease.created_wall_s);
            let elapsed_s = now.saturating_sub(started_at);
            let in_warmup = elapsed_s < PROBE_WARMUP_WINDOW_S;
            if in_warmup
                && self
                    .warmup_checked_at
                    .get(&lease.lease_id)
                    .is_some_and(|at| now - at < PROBE_WARMUP_SPACING_S)
            {
                return false;
            }
            match executor.check_ready(&session, &name).await {
                Ok(ProxyCheckOutcome::Ready(connection)) => {
                    self.probe_ready.insert(lease.lease_id.clone());
                    self.warmup_checked_at.remove(&lease.lease_id);
                    Some(connection)
                }
                Ok(ProxyCheckOutcome::WarmingUp(error)) => {
                    if in_warmup {
                        self.warmup_checked_at.insert(lease.lease_id.clone(), now);
                        info!(
                            lease_id = %lease.lease_id,
                            elapsed_s,
                            remaining_warmup_s = PROBE_WARMUP_WINDOW_S - elapsed_s,
                            %error,
                            "waiting for runtime Jupyter proxy warmup"
                        );
                        return false;
                    }
                    return self.probe_failed(lease, &error.to_string()).await;
                }
                Err(error) => return self.probe_failed(lease, &error.to_string()).await,
            }
        } else {
            None
        };
        if program_kind == CalibrationProgram::G2Signal {
            let result = match ready_connection.as_ref() {
                Some(connection) => {
                    executor
                        .run_g2_with_connection(connection, &program_sha)
                        .await
                }
                None => executor.run_g2(&session, &name, &program_sha).await,
            };
            let report: G2SignalReport = match result {
                Ok(report) => report,
                Err(CalibrationError::G2KernelCleanup { report, source }) => {
                    warn!(%source, "the G2 probe kernel was not deleted");
                    *report
                }
                Err(error) => return self.probe_failed(lease, &error.to_string()).await,
            };
            let recorded = record_gate(
                &self.daemon,
                lease,
                Evidence {
                    gate_id: "G2",
                    status: if report.g2_passed {
                        GateStatus::Pass
                    } else {
                        GateStatus::Fail
                    },
                    source: TrustedGateSource::CalibrationExecutor,
                    image_version: report.runtime_version.clone(),
                    valid_s: G2_VALID_S,
                    summary: report.summary(),
                },
            )
            .await;
            if !recorded {
                return false;
            }
            self.probe_failures.remove(&lease.lease_id);
            self.probe_ready.remove(&lease.lease_id);
            self.warmup_checked_at.remove(&lease.lease_id);
            let reason = if report.g2_passed {
                "G2 signal probe complete"
            } else {
                "G2 signal probe failed"
            };
            return self.stop(lease, reason).await;
        }
        let result = match ready_connection.as_ref() {
            Some(connection) => {
                executor
                    .run_with_connection(connection, &program_sha)
                    .await
            }
            None => executor.run(&session, &name, &program_sha).await,
        };
        let report: CalibrationDiagnosticReport = match result {
            Ok(report) => report,
            // The diagnostic ran. The runtime deletion removes a kernel that stayed.
            Err(CalibrationError::KernelCleanup { report, source }) => {
                warn!(%source, "the diagnostic kernel was not deleted");
                *report
            }
            Err(error) => return self.probe_failed(lease, &error.to_string()).await,
        };
        // An image from an earlier read proves nothing about the runtime that runs now.
        let Some(image) = report.runtime_version.clone().filter(|v| !v.is_empty()) else {
            return self
                .probe_failed(lease, "the image version is unknown")
                .await;
        };
        let gate = evaluate_attach_g4(report.g4_passed, Some(&image));
        let source = gate_source(lease);
        let summary = if report.g4_passed {
            let non_loopback = report.non_loopback_summary();
            if non_loopback.is_empty() {
                format!(
                    "{} listening socket(s), loopback only: true",
                    report.tcp_listeners.len()
                )
            } else {
                format!(
                    "{} listening socket(s), loopback + allowlisted Colab sockets only: {non_loopback}",
                    report.tcp_listeners.len()
                )
            }
        } else {
            let disallowed = report.disallowed_listeners_summary();
            if disallowed.is_empty() {
                format!(
                    "{} listening socket(s), loopback only: false; socket table unreadable",
                    report.tcp_listeners.len()
                )
            } else {
                format!(
                    "{} listening socket(s), loopback only: false; non-loopback: {disallowed}",
                    report.tcp_listeners.len()
                )
            }
        };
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
                image_version: Some(image.clone()),
                valid_s: G4_VALID_S,
                summary,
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
        self.probe_ready.remove(&lease.lease_id);
        self.warmup_checked_at.remove(&lease.lease_id);
        let activated = self.activate(lease, Some(image)).await;
        if activated && lease.job_label == G3_IDLE_CUTOFF_JOB_LABEL {
            self.g3_idle_started_at
                .insert(lease.lease_id.clone(), self.daemon.now().wall_s);
        }
        activated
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
            self.probe_ready.remove(&lease.lease_id);
            self.warmup_checked_at.remove(&lease.lease_id);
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

    /// What shows that a calibration runs away since its first sighting. `Some(Some(rate))` is a
    /// rate above the cap from a reading that lists only this runtime, so G11 is blamed.
    /// `Some(None)` is shared, external or unlisted runaway burn, so the lease stops without blaming
    /// G11.
    async fn runaway(
        &self,
        lease: &RuntimeLeaseRecord,
        from: i64,
        now: i64,
    ) -> Option<Option<MilliCu>> {
        let (subject, name) = (lease.verified_subject_id.clone()?, lease.runtime_name()?);
        let (profile, cap) = (lease.profile_id.clone(), lease.rate_max_mcu_h);
        let readings = self
            .daemon
            .ledger_read(move |writer| writer.verified_readings(&profile, &subject, from, now))
            .await
            .ok()?;
        let above = readings
            .iter()
            .filter(|r| !is_shared(r) && r.lists(&name) && r.rate_mcu_h > cap)
            .map(|r| r.rate_mcu_h)
            .max();
        if above.is_some() {
            return Some(above);
        }
        readings
            .iter()
            .any(|r| is_shared(r) || r.lists_another(&name) || r.rate_mcu_h > cap)
            .then_some(None)
    }

    /// End a calibration as soon as its sample shows the burn rate, or at once if it runs away.
    async fn sample_calibration(&mut self, lease: &RuntimeLeaseRecord) -> bool {
        if matches!(
            self.approved_program(lease).await,
            Some((CalibrationProgram::G2Signal, _))
        ) {
            return self.stop(lease, "G2 signal probe complete").await;
        }
        let Some(from) = lease.runtime_first_seen_wall_s else {
            return false;
        };
        let now = self.daemon.now().wall_s;
        match self.runaway(lease, from, now).await {
            Some(Some(rate)) => {
                return self
                    .stop_for_rate(lease, rate, "the calibration runs away")
                    .await;
            }
            Some(None) => return self.stop(lease, "the calibration runs away").await,
            None => {}
        }
        if now - from < CALIBRATION_SAMPLE_S || !self.other_leases(lease).await.is_empty() {
            return false;
        }
        let Some(burn) = measure_burn(&self.daemon, lease, now).await else {
            return false;
        };
        // The settlement records the other results, one time.
        let verdict = g11_verdict(lease, &burn);
        if !matches!(verdict, G11Verdict::Proven(_)) {
            return false;
        }
        let vram = self
            .calibration_vram
            .get(&lease.lease_id)
            .copied()
            .flatten();
        if !record_g11(&self.daemon, lease, &burn.sample, verdict, vram).await {
            return false;
        }
        self.stop(lease, "calibration sample complete").await
    }

    /// Stop a production runtime that burns faster than the rate that its lease reserved for.
    async fn watch_burn(&mut self, lease: &RuntimeLeaseRecord) -> bool {
        let others = self.other_leases(lease).await;
        // Only a runtime that was seen and is not released adds to the live rate. A lease that
        // has none does not widen the limit of this one.
        let running: Vec<&RuntimeLeaseRecord> = others
            .iter()
            .filter(|other| {
                other.runtime_id.is_some()
                    && !matches!(
                        other.state,
                        LeaseState::ReleaseConfirmed
                            | LeaseState::Settling
                            | LeaseState::Released
                            | LeaseState::Voided
                    )
            })
            .collect();
        // Beside such a lease, the live rate belongs to this one only if the reading lists its
        // runtime and no other.
        if !running.is_empty() && !self.reads_only_runtime_of(lease).await {
            return self.watch_shared_burn(lease, &running).await;
        }
        let now = self.daemon.now().wall_s;
        if let Some(mut burn) = measure_burn(&self.daemon, lease, now).await {
            // Another open lease can have late charges, or a runtime that nothing saw yet. Its use
            // moves the balance too, so only the live rate counts then.
            if !others.is_empty() {
                burn.sample.delta_mcu = 0;
            }
            if let G11Verdict::Exceeded(rate) = g11_verdict(lease, &burn) {
                return self
                    .stop_for_rate(lease, rate, "the runtime burns faster than its plan")
                    .await;
            }
            // The same balance change without proof of its owner still stops the spend.
            if let G11Verdict::Exceeded(_) =
                evaluate_g11_sample(&burn.sample, Some(lease.rate_max_mcu_h))
            {
                return self
                    .stop(lease, "the account burns faster than this lease plan")
                    .await;
            }
        }
        // Without another running lease, an unlisted live rate above the plan still stops the
        // spend, without writing a G11 failure that no list proved.
        if running.is_empty() && self.unlisted_rate_above_plan(lease).await {
            return self
                .stop(
                    lease,
                    "the account burns faster than this lease plan without a runtime list",
                )
                .await;
        }
        if lease.job_label == G3_IDLE_CUTOFF_JOB_LABEL {
            return self.watch_g3_idle_cutoff(lease).await;
        }
        false
    }

    /// Observe a zero-attach G3 idle-cutoff lease passively via `list_runtimes`.
    ///
    /// Never calls `get_runtime` while the runtime is still listed so the probe does not poke the
    /// instance. Only after `list_runtimes` omits it does this confirm absence via `sight()`,
    /// requiring two confirmations at least [`ABSENT_CHECK_SPACING_S`] apart before recording G3.
    async fn watch_g3_idle_cutoff(&mut self, lease: &RuntimeLeaseRecord) -> bool {
        let (Some(provider), Some(name), Some(from), Some(subject)) = (
            self.daemon.provider(),
            lease.runtime_name(),
            lease.runtime_first_seen_wall_s,
            lease.verified_subject_id.clone(),
        ) else {
            return false;
        };
        let (profile, now) = (lease.profile_id.clone(), self.daemon.now().wall_s);
        let omitted = self
            .daemon
            .ledger_read(move |writer| writer.verified_readings(&profile, &subject, from, now))
            .await
            .ok()
            .and_then(|readings| {
                readings.last().and_then(|r| {
                    r.listed_runtimes
                        .as_ref()
                        .map(|list| !list.iter().any(|entry| entry == &name))
                })
            })
            .unwrap_or(false);
        if !omitted {
            self.g3_absent_first_wall_s.remove(&lease.lease_id);
            return false;
        }
        let Some(session) = self.session_for(lease).await else {
            return false;
        };
        match sight(&provider, &session, &name).await {
            Sighting::Present(_) => {
                self.g3_absent_first_wall_s.remove(&lease.lease_id);
                false
            }
            Sighting::Unknown => false,
            Sighting::Absent => {
                let now = self.daemon.now().wall_s;
                let first_absent = *self
                    .g3_absent_first_wall_s
                    .entry(lease.lease_id.clone())
                    .or_insert(now);
                if now.saturating_sub(first_absent) < ABSENT_CHECK_SPACING_S {
                    return false;
                }
                let idle_start = self
                    .g3_idle_started_at
                    .get(&lease.lease_id)
                    .copied()
                    .or(lease.runtime_first_seen_wall_s)
                    .unwrap_or(lease.created_wall_s);
                let idle_cutoff_s = first_absent.saturating_sub(idle_start).max(1);
                let image_label = lease.image_version.as_deref().unwrap_or("unknown");
                let summary = format!(
                    "Unattended {} idle cutoff confirmed in {}s ({}m) on image {}; provider dropped without stop",
                    lease.hardware_key,
                    idle_cutoff_s,
                    idle_cutoff_s / 60,
                    image_label
                );
                let recorded = record_gate(
                    &self.daemon,
                    lease,
                    Evidence {
                        gate_id: "G3",
                        status: GateStatus::Pass,
                        source: TrustedGateSource::DaemonInternal,
                        image_version: lease.image_version.clone(),
                        valid_s: G3_VALID_S,
                        summary,
                    },
                )
                .await;
                if !recorded {
                    return false;
                }
                self.g3_absent_first_wall_s.remove(&lease.lease_id);
                self.g3_idle_started_at.remove(&lease.lease_id);
                self.stop(
                    lease,
                    &format!("G3 natural idle cutoff observed after {idle_cutoff_s}s"),
                )
                .await
            }
        }
    }

    /// True if the newest reading since the first sighting of this lease lists its runtime and
    /// no other. Without a list, or with another runtime in it, the rate is not from this one.
    async fn reads_only_runtime_of(&self, lease: &RuntimeLeaseRecord) -> bool {
        let (Some(from), Some(subject), Some(name)) = (
            lease.runtime_first_seen_wall_s,
            lease.verified_subject_id.clone(),
            lease.runtime_name(),
        ) else {
            return false;
        };
        let (profile, now) = (lease.profile_id.clone(), self.daemon.now().wall_s);
        self.daemon
            .ledger_read(move |writer| {
                let latest = writer
                    .verified_readings(&profile, &subject, from, now)?
                    .pop();
                Ok(latest.is_some_and(|r| !is_shared(&r) && r.lists(&name)))
            })
            .await
            .unwrap_or(false)
    }

    /// True if the newest reading since the first sighting has no runtime list and still burns
    /// faster than this lease alone planned for.
    async fn unlisted_rate_above_plan(&self, lease: &RuntimeLeaseRecord) -> bool {
        let (Some(from), Some(subject)) = (
            lease.runtime_first_seen_wall_s,
            lease.verified_subject_id.clone(),
        ) else {
            return false;
        };
        let (profile, now) = (lease.profile_id.clone(), self.daemon.now().wall_s);
        self.daemon
            .ledger_read(move |writer| writer.verified_readings(&profile, &subject, from, now))
            .await
            .is_ok_and(|readings| {
                readings.last().is_some_and(|r| {
                    r.runtimes_listed_count().is_none_or(|n| n == 0)
                        && !is_shared(r)
                        && r.rate_mcu_h > lease.rate_max_mcu_h
                })
            })
    }

    /// With other runtimes of Cockpit on the account, only the sum of the planned rates is a
    /// limit, and above it each of those leases stops. A reading that shows more runtimes than
    /// the sighted leases proves nothing.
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
                        && r.runtimes_listed_count().is_none_or(|n| n <= own)
                        && r.rate_mcu_h.0 > planned
                })
            });
        if !above {
            return false;
        }
        let mut ids: Vec<String> = std::iter::once(lease)
            .chain(running.iter().copied())
            .filter(|l| l.stop_requested_wall_s.is_none())
            .map(|l| l.lease_id.clone())
            .collect();
        ids.sort_unstable();
        let reason = "the runtimes of this account burn faster than their plans";
        warn!(lease_ids = ?ids, reason, "stopping the runtimes");
        self.daemon
            .stop_leases(
                format!("shared-burn:{}", ids.join("+")),
                ids,
                reason.to_string(),
            )
            .await
            .inspect_err(|error| warn!(%error, "stop not recorded"))
            .is_ok()
    }

    /// A sleep or restart hid the runtime. Read it again before anything else.
    async fn reconcile(&mut self, lease: &RuntimeLeaseRecord) -> bool {
        let (Some(provider), Some(name)) = (self.daemon.provider(), lease.runtime_name()) else {
            return false;
        };
        let Ok(read_removal_seq) = self.daemon.current_removal_seq().await else {
            return false;
        };
        let Some(session) = self.session_for(lease).await else {
            return false;
        };
        match sight(&provider, &session, &name).await {
            Sighting::Unknown => false,
            // The stop path proves the absence and starts the settlement.
            Sighting::Absent => self.stop(lease, "the runtime is gone").await,
            // An image change alone is no sleep: only a new G4 is missing.
            Sighting::Present(_)
                if lease.sleep_policy == SleepPolicy::StopOnSleep
                    && (lease.slept || !lease.image_changed) =>
            {
                self.stop(lease, "the Mac slept and this lease stops on sleep")
                    .await
            }
            Sighting::Present(runtime) => self.resume(lease, runtime, read_removal_seq).await,
        }
    }

    /// Take a runtime that kept running over a sleep back into use. It becomes active only with
    /// a G4 pass of this lease for the image that it has now; else G4 runs first.
    async fn resume(
        &mut self,
        lease: &RuntimeLeaseRecord,
        runtime: RuntimeResource,
        read_removal_seq: i64,
    ) -> bool {
        let wrong_device = runtime.spec.canonical_key() != lease.hardware_key;
        // Only the image that runs now counts. Without it, or after an image change, G4 runs
        // again.
        let image = runtime
            .version
            .clone()
            .filter(|v| !v.is_empty() && !lease.image_changed);
        // This stops a runtime with other hardware.
        if !record_sighting(&self.daemon, lease, runtime, read_removal_seq).await || wrong_device {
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
///
/// Read `read_removal_seq` before the request that showed the runtime. False also for an answer
/// that is older than the removal of the runtime.
pub(crate) async fn record_sighting(
    daemon: &DaemonHandle,
    lease: &RuntimeLeaseRecord,
    runtime: RuntimeResource,
    read_removal_seq: i64,
) -> bool {
    let Some(runtime_id) = runtime.name.strip_prefix("runtimes/") else {
        return false;
    };
    let observed = ObservedRuntime {
        runtime_id: runtime_id.to_string(),
        hardware_key: runtime.spec.canonical_key(),
        image_version: runtime.version,
        wall_s: daemon.now().wall_s,
        read_removal_seq,
    };
    let wrong_device = observed.hardware_key != lease.hardware_key;
    let id = lease.lease_id.clone();
    let saved = daemon
        .ledger(move |writer| {
            let applied = writer.record_runtime_observed(&id, &observed)?;
            let state = writer.runtime_lease(&id)?.state;
            let ended = matches!(
                state,
                LeaseState::ReleaseConfirmed
                    | LeaseState::Settling
                    | LeaseState::Released
                    | LeaseState::Voided
            );
            Ok((applied, applied && ended))
        })
        .await
        .inspect_err(|error| warn!(%error, "sighting not saved"));
    if let Ok((false, _)) = saved {
        info!(lease_id = %lease.lease_id, "a sighting from before the removal is discarded");
        return false;
    }
    if let Ok((_, true)) = saved {
        warn!(lease_id = %lease.lease_id, "a removed runtime appeared again; deleting it");
        daemon.stop_notifier().notify_one();
    }
    let saved = saved.is_ok();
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

/// Record a trusted v6 `G3` failure when an active zero-attach G3 idle-cutoff lease hits its
/// hard TTL deadline without the provider reclaiming it first.
pub(crate) async fn record_g3_deadline_failure(daemon: &DaemonHandle, lease: &RuntimeLeaseRecord) {
    if lease.job_label != G3_IDLE_CUTOFF_JOB_LABEL
        || lease.state != LeaseState::Active
        || lease.runtime_id.is_none()
        || lease.stop_requested_wall_s.is_some()
    {
        return;
    }
    let id = lease.lease_id.clone();
    if daemon
        .ledger_read(move |writer| writer.lease_failed_gate(&id, "G3"))
        .await
        .unwrap_or(false)
    {
        return;
    }
    let summary = format!(
        "Unattended {} survived full {}s TTL without provider idle cutoff; stopped by daemon deadline",
        lease.hardware_key, lease.ttl_s.0
    );
    let _ = record_gate(
        daemon,
        lease,
        Evidence {
            gate_id: "G3",
            status: GateStatus::Fail,
            source: TrustedGateSource::DaemonInternal,
            image_version: lease.image_version.clone(),
            valid_s: G3_VALID_S,
            summary,
        },
    )
    .await;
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
