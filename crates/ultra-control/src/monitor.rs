//! Noninteractive adapter for the installed Colab CLI. The helper can emit only
//! an account digest, display measurements, inventory and a fixed error vocabulary.
use crate::collectors::{
    ColabUsageReading, ceil_rate_to_mcu_h, floor_cu_to_mcu, parse_colab_usage_output,
    resolve_colab_bin,
};
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};
use ultra_contract::{
    AccountProfileView, AccountReading, ColabAuth, ColabCheck, ColabInventory, ColabIssue,
    ColabStage, DEFAULT_PROFILE_ID,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    stage: ColabStage,
    issue: Option<ColabIssue>,
    account_id: Option<String>,
    #[serde(default)]
    email_hash: Option<String>,
    usage: Option<String>,
    usage_raw: Option<UsageRaw>,
    timings_ms: Option<BTreeMap<String, u64>>,
    #[serde(default)]
    inventory: ColabInventory,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UsageRaw {
    balance_cu: f64,
    rate_cu_h: f64,
    assignments: u32,
}

fn failure(
    auth: ColabAuth,
    checked_wall_s: i64,
    stage: ColabStage,
    issue: ColabIssue,
) -> ColabCheck {
    ColabCheck {
        checked_wall_s,
        auth,
        account_id: None,
        issue: Some(issue),
        stage,
        reading: None,
        inventory: Default::default(),
    }
}

fn valid_hex64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn decode_with_email(auth: ColabAuth, at: i64, bytes: &[u8]) -> (ColabCheck, Option<String>) {
    let invalid = || (failure(auth, at, ColabStage::Cli, ColabIssue::InvalidReading), None);
    let Ok(probe) = serde_json::from_slice::<Probe>(bytes) else {
        return invalid();
    };
    let Some(id) = probe.account_id else {
        return (
            failure(
                auth,
                at,
                probe.stage,
                probe.issue.unwrap_or(ColabIssue::Identity),
            ),
            None,
        );
    };
    if !valid_hex64(&id) || probe.stage != ColabStage::Usage {
        return invalid();
    }
    let email_hash = probe
        .email_hash
        .map(|h| h.to_ascii_lowercase())
        .filter(|h| valid_hex64(h));
    if let Some(timings) = &probe.timings_ms {
        tracing::debug!(
            refresh = ?timings.get("refresh"), identity = ?timings.get("identity"),
            usage = ?timings.get("usage"), inventory = ?timings.get("inventory"),
            total = ?timings.get("total"), "colab observation stage timings in milliseconds"
        );
    }
    let reading = if probe.issue.is_some() {
        None
    } else if let Some(raw) = probe.usage_raw {
        floor_cu_to_mcu(raw.balance_cu)
            .zip(ceil_rate_to_mcu_h(raw.rate_cu_h))
            .map(|(balance_mcu, rate_mcu_h)| ColabUsageReading {
                balance_mcu,
                rate_mcu_h,
                active_assignments: raw.assignments,
            })
    } else {
        probe
            .usage
            .as_deref()
            .and_then(|raw| parse_colab_usage_output(raw).ok())
    };
    let reading = reading.map(|r| AccountReading {
        observed_wall_s: at,
        balance_mcu: r.balance_mcu,
        rate_mcu_h: r.rate_mcu_h,
        active_assignments: r.active_assignments,
    });
    let check = ColabCheck {
        checked_wall_s: at,
        auth,
        account_id: Some(id),
        stage: probe.stage,
        issue: reading
            .is_none()
            .then_some(probe.issue.unwrap_or(ColabIssue::InvalidReading)),
        reading,
        inventory: probe.inventory,
    };
    (check, email_hash)
}

#[cfg(test)]
fn decode(auth: ColabAuth, at: i64, bytes: &[u8]) -> ColabCheck {
    decode_with_email(auth, at, bytes).0
}

pub(crate) async fn collect(at: i64) -> ColabCheck {
    let default_profile = AccountProfileView {
        profile_id: DEFAULT_PROFILE_ID.into(),
        alias: "Personal".into(),
        short_code: "PER".into(),
        display_order: 0,
        enabled: true,
        colab_auth: ColabAuth::Oauth,
        keychain_service: "google-colab-cli".into(),
        keychain_account: "oauth_token".into(),
        gcp_project_id: None,
        bq_billing_table: None,
        gcloud_config: None,
        adc_credentials_path: None,
        verified_subject_id: None,
    };
    collect_for_account(&default_profile, at).await
}

pub(crate) async fn collect_for_account(profile: &AccountProfileView, at: i64) -> ColabCheck {
    collect_for_account_with_email(profile, at).await.0
}

pub(crate) async fn collect_for_account_with_email(
    profile: &AccountProfileView,
    at: i64,
) -> (ColabCheck, Option<String>) {
    let auth = if profile.profile_id == DEFAULT_PROFILE_ID {
        match std::env::var("ULTRA_COLAB_AUTH").as_deref() {
            Ok("adc") => ColabAuth::Adc,
            Ok("oauth") => ColabAuth::Oauth,
            Err(std::env::VarError::NotPresent) => profile.colab_auth,
            _ => {
                return (
                    failure(
                        ColabAuth::Invalid,
                        at,
                        ColabStage::Credentials,
                        ColabIssue::Configuration,
                    ),
                    None,
                );
            }
        }
    } else {
        profile.colab_auth
    };
    if auth == ColabAuth::Invalid {
        return (
            failure(
                ColabAuth::Invalid,
                at,
                ColabStage::Credentials,
                ColabIssue::Configuration,
            ),
            None,
        );
    }
    let fail = |issue| (failure(auth, at, ColabStage::Cli, issue), None);
    let Some(cli) = resolve_colab_bin() else {
        return fail(ColabIssue::CliMissing);
    };
    let Ok(path) = Path::new(&cli).canonicalize() else {
        return fail(ColabIssue::CliMissing);
    };
    // Use the venv executable without resolving the python symlink out of its venv.
    let Some(python) = path
        .parent()
        .map(|dir| dir.join("python"))
        .filter(|p| p.is_file())
    else {
        return fail(ColabIssue::CliUnsupported);
    };
    let mut cmd = Command::new(python);
    cmd.args([
        "-I",
        "-B",
        "-c",
        include_str!("colab_observe.py"),
        if auth == ColabAuth::Adc {
            "adc"
        } else {
            "oauth"
        },
        "--progress",
    ])
    .env_clear()
    .env("PATH", "/usr/bin:/bin")
    .env("HOME", std::env::var_os("HOME").unwrap_or_default())
    .env("ULTRA_KEYCHAIN_SERVICE", &profile.keychain_service)
    .env("ULTRA_KEYCHAIN_ACCOUNT", &profile.keychain_account)
    .stdin(Stdio::null())
    .stderr(Stdio::null());

    // Resolve per-account quota project without allowing an unrelated gcloud switch to redirect it.
    static DEFAULT_PROJECT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let project = if let Some(ref explicit) = profile.gcp_project_id {
        Some(explicit.clone())
    } else if let Some(ref cfg_name) = profile.gcloud_config {
        crate::gcp_http::resolve_gcp_project_for_config(None, Some(cfg_name))
    } else if profile.profile_id == DEFAULT_PROFILE_ID {
        DEFAULT_PROJECT
            .get_or_init(|| {
                let config = crate::collectors::CollectorConfig::from_env();
                crate::gcp_http::resolve_gcp_project_fast(config.gcp_project.as_deref())
            })
            .clone()
    } else {
        None
    };
    if let Some(project) = project {
        cmd.env("ULTRA_GCP_PROJECT", project);
    }
    if auth == ColabAuth::Adc {
        if let Some(ref explicit_adc) = profile.adc_credentials_path {
            cmd.env("GOOGLE_APPLICATION_CREDENTIALS", explicit_adc);
        } else if profile.profile_id == DEFAULT_PROFILE_ID
            && let Some(path) = std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS")
        {
            cmd.env("GOOGLE_APPLICATION_CREDENTIALS", path);
        }
    }
    run_helper_with_email(cmd, auth, at, Duration::from_secs(18)).await
}

#[cfg(test)]
async fn run_helper(cmd: Command, auth: ColabAuth, at: i64, limit: Duration) -> ColabCheck {
    run_helper_with_email(cmd, auth, at, limit).await.0
}

async fn run_helper_with_email(
    mut cmd: Command,
    auth: ColabAuth,
    at: i64,
    limit: Duration,
) -> (ColabCheck, Option<String>) {
    const FRAME_LIMIT: usize = 65_536;
    let fail = |issue| (failure(auth, at, ColabStage::Cli, issue), None);
    let Ok(mut child) = cmd.stdout(Stdio::piped()).kill_on_drop(true).spawn() else {
        return fail(ColabIssue::CliUnsupported);
    };
    // The helper flushes one JSON line before each optional read and one at exit.
    // Keep only the last complete line, so a check contributes at most one ledger entry.
    let mut output = Vec::new();
    let Some(pipe) = child.stdout.take() else {
        return fail(ColabIssue::CliUnsupported);
    };
    let mut stdout = pipe.take((4 * FRAME_LIMIT + 1) as u64);
    let result = timeout(limit, async {
        stdout.read_to_end(&mut output).await?;
        if output.len() > 4 * FRAME_LIMIT {
            return Err(std::io::Error::other("oversized Colab response"));
        }
        child.wait().await
    })
    .await;
    let timed_out = match result {
        Err(_) => true,
        Ok(Ok(status)) if status.success() && output.ends_with(b"\n") => false,
        _ => return fail(ColabIssue::CliUnsupported),
    };
    let Some(end) = output.iter().rposition(|&b| b == b'\n') else {
        return fail(ColabIssue::Timeout);
    };
    let start = output[..end]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |pos| pos + 1);
    let frame = &output[start..end];
    if frame.len() > FRAME_LIMIT {
        return fail(ColabIssue::InvalidReading);
    }
    let (check, email_hash) = decode_with_email(auth, at, frame);
    if timed_out && check.reading.is_none() {
        fail(ColabIssue::Timeout)
    } else {
        (check, email_hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::DaemonHandle;
    use ultra_contract::{
        AdmissionBannerState, IpcEnvelope, IpcRequest, IpcResponse, PROTOCOL_VERSION,
        decode_postcard_payload,
    };
    use ultra_domain::{AdmissionPolicy, MilliCu};
    use ultra_engine::{CockpitEngine, read_host_clock};
    use ultra_store::LedgerWriter;

    #[tokio::test]
    async fn only_a_complete_observation_can_survive_an_inventory_timeout() {
        let frame = serde_json::json!({
            "stage":"usage", "account_id":"a".repeat(64),
            "usage":"Current balance: 1400.00 compute units\nUsage rate: 0.00/hr\nActive assignments: 0",
            "inventory":{"tier":"PRO_PLUS","eligibility_error":"timeout","runtimes_error":"timeout"}
        });
        for complete in [true, false] {
            let mut child = Command::new("/bin/sh");
            let text = if complete {
                format!("{frame}\n{{")
            } else {
                frame.to_string()
            };
            child.args(["-c", r#"printf %s "$1"; exec /bin/sleep 3"#, "test", &text]);
            let check = run_helper(child, ColabAuth::Oauth, 10, Duration::from_millis(250)).await;
            if complete {
                assert_eq!(check.reading.unwrap().balance_mcu, MilliCu(1400000));
                assert_eq!(check.inventory.tier.as_deref(), Some("PRO_PLUS"));
                assert_eq!(check.inventory.runtimes_error, Some(ColabIssue::Timeout));
            } else {
                assert_eq!(check.issue, Some(ColabIssue::Timeout));
                assert!(check.reading.is_none());
            }
        }
    }

    #[test]
    fn inventory_errors_preserve_the_balance_across_the_wire() {
        let raw = serde_json::json!({
            "stage":"usage","account_id":"a".repeat(64),
            "usage":"Current balance: 1400.00 compute units\nUsage rate: 0.00/hr\nActive assignments: 0",
            "inventory":{"runtimes":[],"subscription_error":"service_disabled",
                         "eligibility_error":"project_unavailable"}
        });
        let check = decode(ColabAuth::Oauth, 10, raw.to_string().as_bytes());
        let frame = ultra_contract::encode_postcard_frame(&check).unwrap();
        let decoded: ColabCheck = decode_postcard_payload(&frame[6..]).unwrap();
        assert_eq!(decoded, check);
        assert_eq!(decoded.reading.unwrap().balance_mcu, MilliCu(1400000));
        assert_eq!(
            decoded.inventory.subscription_error,
            Some(ColabIssue::ServiceDisabled)
        );
        assert_eq!(
            decoded.inventory.eligibility_error,
            Some(ColabIssue::ProjectUnavailable)
        );
    }

    fn sample(at: i64, subject: char, count: u32) -> ColabCheck {
        let data = serde_json::json!({
            "stage": "usage", "account_id": subject.to_string().repeat(64),
            "usage": format!("Current balance: 742.50 compute units\nUsage rate: 12.88/hr\nActive assignments: {count}"),
            "inventory": {"tier":"PRO_PLUS","runtimes":[{"name":"runtimes/r-123","hardware":"GPU A100 HIGHMEM"}],
                         "eligible":["TPU v6e-1"]}
        });
        decode(ColabAuth::Oauth, at, data.to_string().as_bytes())
    }

    #[test]
    fn raw_usage_is_conservative_and_legacy_remains_supported() {
        let mut raw = serde_json::json!({"stage":"usage", "account_id":"a".repeat(64),
            "usage":"Current balance: 999.00 compute units\nUsage rate: 0.00/hr\nActive assignments: 0",
            "usage_raw":{"balance_cu":123.4569,"rate_cu_h":2.5881,"assignments":1},
            "timings_ms":{"usage":1}});
        let read = |v: &serde_json::Value| decode(ColabAuth::Oauth, 10, v.to_string().as_bytes());
        let reading = read(&raw).reading.unwrap();
        assert_eq!(reading.balance_mcu, MilliCu(123_456));
        assert_eq!(reading.rate_mcu_h, MilliCu(2_589));
        raw["usage_raw"]["rate_cu_h"] = 2.588.into();
        assert_eq!(read(&raw).reading.unwrap().rate_mcu_h, MilliCu(2_588));
        raw["usage_raw"]["balance_cu"] = (-1).into();
        assert_eq!(read(&raw).issue, Some(ColabIssue::InvalidReading));
        raw["usage_raw"]["balance_cu"] = 1.into();
        raw["usage_raw"]["rate_cu_h"] = (-1).into();
        assert_eq!(read(&raw).issue, Some(ColabIssue::InvalidReading));
        for invalid in ["NaN", "Infinity", "-Infinity"] {
            let bytes = format!(r#"{{"stage":"usage","account_id":"{}","usage_raw":{{"balance_cu":{},"rate_cu_h":0,"assignments":0}}}}"#, "a".repeat(64), invalid);
            assert_eq!(decode(ColabAuth::Oauth, 10, bytes.as_bytes()).issue, Some(ColabIssue::InvalidReading));
        }
        raw.as_object_mut().unwrap().remove("usage_raw");
        assert_eq!(read(&raw).reading.unwrap().balance_mcu, MilliCu(999_000));
    }

    #[test]
    fn rejects_missing_count_and_discards_private_diagnostics() {
        let raw = serde_json::json!({"stage":"usage","account_id":"a".repeat(64),
            "usage":"Current balance: 1.00 compute units\nUsage rate: 0.00/hr\nprivate-token"});
        let check = decode(ColabAuth::Adc, 10, raw.to_string().as_bytes());
        assert_eq!(check.issue, Some(ColabIssue::InvalidReading));
        assert!(check.reading.is_none());
        assert!(!format!("{check:?}").contains("private-token"));
        let rejected = decode(
            ColabAuth::Adc,
            10,
            br#"{"stage":"credentials","issue":"rejected"}"#,
        );
        assert_eq!(rejected.auth, ColabAuth::Adc);
        assert_eq!(rejected.issue, Some(ColabIssue::Rejected));
    }

    #[tokio::test]
    async fn failed_ledger_update_hides_old_data_and_recovers_on_a_valid_check() {
        let now = read_host_clock().wall_s;
        let writer = LedgerWriter::open_in_memory(now).unwrap();
        let daemon =
            DaemonHandle::spawn(CockpitEngine::new(writer, AdmissionPolicy::default())).unwrap();
        assert!(daemon.record_colab(sample(now, 'a', 1)).await);
        let mut invalid = sample(now, 'b', 1);
        invalid.reading.as_mut().unwrap().balance_mcu = MilliCu(-1);
        assert!(!daemon.record_colab(invalid).await);
        let view = daemon.latest_snapshot().colab_api.unwrap().monitor.unwrap();
        assert!(view.storage_error && view.history.is_empty() && view.estimated_minutes.is_none());
        assert!(daemon.record_colab(sample(now, 'a', 1)).await);
        let view = daemon.latest_snapshot().colab_api.unwrap().monitor.unwrap();
        assert!(!view.storage_error);
        assert_eq!(view.history.len(), 2);
    }

    #[tokio::test]
    async fn real_actor_and_wire_preserve_observations_but_never_mix_accounts() {
        let now = read_host_clock().wall_s;
        let writer = LedgerWriter::open_in_memory(now).unwrap();
        let daemon =
            DaemonHandle::spawn(CockpitEngine::new(writer, AdmissionPolicy::default())).unwrap();
        assert!(!daemon.latest_snapshot().allowances.colab_balance_recorded);
        let mut pushes = daemon.subscribe_snapshots();
        assert!(daemon.record_colab(sample(now - 5, 'a', 1)).await);
        pushes.changed().await.unwrap();
        let snap = daemon.latest_snapshot();
        let bundle = daemon.latest_snapshot_bundle();
        let resp: IpcResponse =
            decode_postcard_payload(&bundle.ipc_snapshot_postcard[6..]).unwrap();
        assert!(resp.ok);
        let public = std::str::from_utf8(bundle.snapshot_json()).unwrap();
        assert!(!public.contains("runtimes/r-123"));
        assert!(!public.contains(&"a".repeat(64)));
        let json = serde_json::to_vec(&resp).unwrap();
        assert_eq!(serde_json::from_slice::<IpcResponse>(&json).unwrap(), resp);
        assert!(
            std::str::from_utf8(&json)
                .unwrap()
                .contains("runtimes/r-123")
        );
        assert_eq!(snap.allowances.colab_available_mcu, MilliCu(742500));
        assert_eq!(snap.admission_state, AdmissionBannerState::Blocked);
        assert_eq!(snap.gates.len(), 12);
        let api = snap.colab_api.unwrap();
        assert_eq!(api.active_assignments, Some(1));
        let view = api.monitor.unwrap();
        assert_eq!(view.estimated_minutes, Some(3086));
        assert_eq!(
            view.check.unwrap().inventory.runtimes.unwrap()[0].name,
            "runtimes/r-123"
        );

        let mut outage = sample(now, 'a', 1);
        outage.reading = None;
        outage.issue = Some(ColabIssue::Network);
        assert!(daemon.record_colab(outage.clone()).await);
        let failed = daemon.latest_snapshot();
        let api = failed.colab_api.unwrap();
        assert!(!failed.allowances.colab_balance_recorded);
        assert_eq!((api.live_rate_mcu_h, api.active_assignments), (None, None));
        let view = api.monitor.unwrap();
        assert!(view.stale && view.estimated_minutes.is_none());
        assert_eq!(view.history[0].observed_wall_s, now - 5);
        assert!(failed.ledger_age_s >= 5);

        outage.account_id = Some("b".repeat(64));
        assert!(daemon.record_colab(outage).await);
        assert!(
            daemon
                .latest_snapshot()
                .colab_api
                .unwrap()
                .monitor
                .unwrap()
                .history
                .is_empty()
        );
        let mut idle = sample(now, 'b', 0);
        idle.reading.as_mut().unwrap().rate_mcu_h = MilliCu::ZERO;
        assert!(daemon.record_colab(idle).await);
        let view = daemon.latest_snapshot().colab_api.unwrap().monitor.unwrap();
        assert_eq!(view.history.len(), 1);
        assert_eq!(view.estimated_minutes, None);
        assert!(daemon.record_colab(sample(now - 1800, 'b', 1)).await);
        let view = daemon.latest_snapshot().colab_api.unwrap().monitor.unwrap();
        assert!(view.stale && view.estimated_minutes.is_none());
        assert!(
            daemon
                .record_colab(failure(
                    ColabAuth::Adc,
                    now,
                    ColabStage::Credentials,
                    ColabIssue::Rejected
                ))
                .await
        );
        assert!(
            daemon
                .latest_snapshot()
                .colab_api
                .unwrap()
                .monitor
                .unwrap()
                .history
                .is_empty()
        );
    }

    #[tokio::test]
    async fn elapsed_cooldown_manual_entry_and_zero_assignments_cannot_settle() {
        let now = read_host_clock().wall_s;
        let writer = LedgerWriter::open_in_memory(now).unwrap();
        writer.raw_connection().execute_batch("INSERT INTO leases
            (lease_id, idempotency_key, owner_id, lane, accelerator, state, rate_max_mcu_h,
            ttl_s, tail_s, reserved_mcu, created_wall_s, release_confirmed_wall_s, job_label,
            hardware_key, quarantined)
            VALUES ('legacy','key','TPSExperiments','GPU','G4','SETTLING',1000,60,960,4000,1,2,'test',
            'VARIANT_GPU/G4/SHAPE_STANDARD',1)").unwrap();
        let daemon =
            DaemonHandle::spawn(CockpitEngine::new(writer, AdmissionPolicy::default())).unwrap();
        let send = |request| {
            daemon.dispatch(IpcEnvelope {
                protocol_version: PROTOCOL_VERSION,
                caller: "collector".into(),
                idempotency_key: "spoof".into(),
                request,
            })
        };
        assert!(
            send(IpcRequest::RecordBalanceRefresh {
                account_id: None,
                balance_mcu: MilliCu(900000),
                observed_wall_s: now,
                oldest_tranche_age_days: 99
            })
            .await
            .ok
        );
        let mut idle = sample(now, 'a', 0);
        idle.inventory.runtimes = Some(vec![]);
        assert!(daemon.record_colab(idle).await);
        daemon.trigger_clock_tick().await.unwrap();
        assert!(
            !send(IpcRequest::FinalizeSettlement {
                lease_id: "legacy".into()
            })
            .await
            .ok
        );
        let snap = daemon.latest_snapshot();
        let owner = snap
            .owners
            .iter()
            .find(|o| o.owner_id == "TPSExperiments")
            .unwrap();
        assert_eq!(owner.colab_reserved_mcu, MilliCu(4000));
        assert_eq!(owner.colab_remaining_mcu.0, owner.colab_limit_mcu.0 - 4000);
        assert_eq!(owner.colab_used_mcu, MilliCu::ZERO);
        assert!(snap.settlement.awaiting_balance_refresh);
        assert_eq!(snap.allowances.colab_floor_mcu, MilliCu(80000));
        let view = snap.colab_api.unwrap().monitor.unwrap();
        assert_eq!(view.manual.unwrap().balance_mcu, MilliCu(900000));
        assert!(view.estimated_minutes.is_none());
        assert_eq!(view.history[0].balance_mcu, MilliCu(742500));
    }

    #[tokio::test]
    async fn multi_account_actor_records_both_profiles_and_redacts_public_snapshot() {
        let now = read_host_clock().wall_s;
        let writer = LedgerWriter::open_in_memory(now).unwrap();
        let daemon =
            DaemonHandle::spawn(CockpitEngine::new(writer, AdmissionPolicy::default())).unwrap();
        let mut per_check = sample(now, 'a', 0);
        per_check.reading.as_mut().unwrap().balance_mcu = MilliCu(1_400_000);
        per_check.reading.as_mut().unwrap().rate_mcu_h = MilliCu::ZERO;
        let mut lsc_check = sample(now, 'b', 1);
        lsc_check.reading.as_mut().unwrap().balance_mcu = MilliCu(1_000_000);
        assert!(daemon.record_colab_for_profile("per", per_check).await);
        assert!(daemon.record_colab_for_profile("lsc", lsc_check).await);

        let snap = daemon.latest_snapshot();
        assert_eq!(snap.accounts.len(), 2);
        assert_eq!(snap.accounts[0].profile.short_code, "PER");
        assert_eq!(snap.accounts[0].colab_available_mcu, MilliCu(1_400_000));
        assert_eq!(snap.accounts[1].profile.short_code, "LSC");
        assert_eq!(snap.accounts[1].colab_available_mcu, MilliCu(1_000_000));
        assert_eq!(snap.allowances.colab_available_mcu, MilliCu(2_400_000));
        assert!(snap.accounts[1].duplicate_of_profile_id.is_none());

        let bundle = daemon.latest_snapshot_bundle();
        let public = std::str::from_utf8(bundle.snapshot_json()).unwrap();
        assert!(!public.contains("runtimes/r-123"));
        assert!(!public.contains(&"a".repeat(64)));
        assert!(!public.contains(&"b".repeat(64)));
    }
}
