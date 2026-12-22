use std::collections::BTreeSet;
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use ultra_domain::HardwareSpecKey;

use super::*;
use crate::{decode_postcard_payload, encode_postcard_frame};

const ENVELOPE: &str = include_str!("../../fixtures/v4_ipc_envelope.json");
const VOIDED_LEASE: &str = include_str!("../../fixtures/v4_runtime_lease_voided.json");
const STOP_TIMELINE: &str = include_str!("../../fixtures/v4_stop_timeline.json");
const UPSERT_ACCOUNT: &str = include_str!("../../fixtures/v4_upsert_account_envelope.json");
const CALIBRATION_SHA256: &str = "cbeda3df6329aaa71cbacdf97fe2935a31bc7eed48dd2b2ff7ba8070632cbbf4";

fn s(value: &str) -> String {
    value.to_string()
}

fn lease_request() -> RuntimeLeaseRequest {
    RuntimeLeaseRequest {
        profile_id: s("per"),
        owner_id: s("vox"),
        hardware_key: s("VARIANT_GPU/L4/SHAPE_STANDARD"),
        workload: WorkloadProfile::InteractiveCompute,
        sleep_policy: SleepPolicy::StopOnSleep,
        ttl_s: Seconds(3_600),
        tail_s: None,
        job_label: s("smoke"),
        approval_id: Some(s("approval-1")),
        replacing_lease_id: None,
    }
}

fn calibration_approval() -> CalibrationApprovalRequest {
    CalibrationApprovalRequest {
        profile_id: s("lsc"),
        owner_id: s("vox"),
        hardware_key: s("VARIANT_GPU/H100/SHAPE_STANDARD"),
        diagnostic_sha256: s("9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"),
        max_ttl_s: Seconds(900),
        max_reservation_mcu: MilliCu(31_500),
        expires_wall_s: 1_797_000_900,
    }
}

/// One request of each variant, with its tier.
fn every_request() -> Vec<(PublicIpcRequest, IpcTier)> {
    use IpcTier::{EmergencyStop, HumanGated, ReadOnly, SignedClient};
    use PublicIpcRequest as R;
    vec![
        (
            R::StopSelected {
                lease_ids: vec![s("a")],
                reason: s("r"),
            },
            EmergencyStop,
        ),
        (
            R::StopAllConfirmed {
                expected_lease_ids: vec![s("a")],
                reason: s("r"),
            },
            EmergencyStop,
        ),
        (
            R::Disconnect {
                lease_id: s("a"),
                connection_id: None,
            },
            EmergencyStop,
        ),
        (
            R::ApproveRuntime(RuntimeApprovalRequest {
                profile_id: s("per"),
                owner_id: s("vox"),
                hardware_key: s("VARIANT_TPU/V6E1/SHAPE_STANDARD"),
                workload: WorkloadProfile::AgentExecution,
                sleep_policy: SleepPolicy::KeepRunning,
                max_ttl_s: Seconds(60),
                max_reservation_mcu: MilliCu(1),
                expires_wall_s: 2,
            }),
            HumanGated,
        ),
        (R::ApproveCalibration(calibration_approval()), HumanGated),
        (
            R::StartCalibration {
                approval_id: s("a"),
                profile_id: s("per"),
                ttl_s: Seconds(1),
                diagnostic_sha256: s("d"),
            },
            HumanGated,
        ),
        (R::ClearReconciliation { note: s("n") }, HumanGated),
        (
            R::ConfirmAmbiguousAbsent {
                lease_id: s("a"),
                note: s("n"),
            },
            HumanGated,
        ),
        (
            R::ClearUnresolvedHold {
                settlement_id: s("a"),
                note: s("n"),
            },
            HumanGated,
        ),
        (
            R::UpsertAccount(AccountUpsertRequest {
                profile_id: s("per"),
                alias: s("Personal"),
                short_code: s("PER"),
                colab_auth: ColabAuth::Oauth,
                keychain_service: s("k"),
                keychain_account: s("a"),
                gcp_project_id: None,
                bq_billing_table: None,
                gcloud_config: None,
                adc_credentials_path: None,
                enabled: true,
            }),
            HumanGated,
        ),
        (R::RequestRuntime(lease_request()), SignedClient),
        (R::ConnectRuntime { lease_id: s("a") }, SignedClient),
        (
            R::SetActiveAgyAccount {
                profile_id: s("per"),
            },
            SignedClient,
        ),
        (
            R::RecordGcpSpend {
                account_id: None,
                owner_id: s("vox"),
                project_id: s("p"),
                route: s("r"),
                cost_uusd: MicroUsd(25_000),
            },
            SignedClient,
        ),
        (
            R::RecordFlowUsage {
                owner_id: s("vox"),
                video_delta: -1,
                music_delta: 2,
                note: s("n"),
            },
            SignedClient,
        ),
        (R::TriggerReconcile, SignedClient),
        (R::SyncTelemetry, SignedClient),
        (R::SyncTelemetryWait, SignedClient),
        (R::RefreshColab, SignedClient),
        (
            R::RefreshColabAccount {
                profile_id: s("per"),
            },
            SignedClient,
        ),
        (R::Ping, ReadOnly),
        (R::GetSnapshot, ReadOnly),
        (
            R::Subscribe {
                since_seq: u64::MAX,
            },
            ReadOnly,
        ),
        (R::RunDoctor, ReadOnly),
        (R::RunLocalProbes, SignedClient),
        (
            R::RunGateVerifiers {
                profile_id: s("per"),
                gates: vec![s("G5")],
            },
            SignedClient,
        ),
        (
            R::Search {
                query: s("q"),
                limit: 5,
            },
            ReadOnly,
        ),
        (
            R::ApproveGceBuild(sample_gce_approval()),
            HumanGated,
        ),
        (
            R::RequestGceBuild(GceLeaseRequest {
                spec: sample_gce_spec(),
                ttl_s: Seconds(3_600),
                tail_s: None,
                approval_id: s("gce-app-1"),
                build_id: s("build-1"),
            }),
            SignedClient,
        ),
        (
            R::StopGceBuilds {
                lease_ids: vec![s("gce-1")],
                reason: s("stop"),
            },
            EmergencyStop,
        ),
        (R::GetGceStatus, ReadOnly),
    ]
}

fn sample_gce_spec() -> GceBuildSpec {
    GceBuildSpec {
        profile_id: s("per"),
        owner_id: s("RedOrca"),
        project_id: s("my-ai-searcher-1681174227601"),
        zone: s("us-central1-a"),
        machine_type: s("e2-standard-8"),
        provisioning_model: ultra_domain::GceProvisioningModel::Standard,
        disk_size_gb: 60,
        vm_image: s("projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64"),
        service_account: s("redorca-iso-builder@my-ai-searcher-1681174227601.iam.gserviceaccount.com"),
        network: s("global/networks/default"),
        bootstrap_sha256: s("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        bundle_gcs_uri: s("gs://my-ai-searcher-1681174227601-batch-processing/redorca/bundles/b1.tar.gz"),
        bundle_generation: s("1700000000001"),
        bundle_sha256: s("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
        output_gcs_prefix: s("gs://my-ai-searcher-1681174227601-batch-processing/redorca/builds"),
        sleep_policy: SleepPolicy::StopOnSleep,
    }
}

fn sample_gce_approval() -> GceApprovalRequest {
    GceApprovalRequest {
        spec: sample_gce_spec(),
        max_ttl_s: Seconds(3_600),
        max_reservation_uusd: MicroUsd(341_250),
        expires_wall_s: 1_797_000_900,
    }
}

fn variant_name(request: &PublicIpcRequest) -> String {
    match serde_json::to_value(request).unwrap() {
        Value::String(name) => name,
        Value::Object(map) => map.keys().next().unwrap().clone(),
        other => panic!("unexpected request shape: {other}"),
    }
}

/// The variant names that serde itself accepts, read from its "unknown variant" error.
fn names_that_serde_accepts() -> BTreeSet<String> {
    let error = serde_json::from_str::<PublicIpcRequest>("\"NoSuchVariant\"")
        .unwrap_err()
        .to_string();
    let (_, expected) = error.split_once("expected one of ").unwrap();
    expected
        .split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect()
}

#[test]
fn every_public_request_has_its_tier_and_the_table_covers_all_variants() {
    let table = every_request();
    for (request, tier) in &table {
        assert_eq!(request.tier(), *tier, "{request:?}");
    }
    let covered: BTreeSet<String> = table.iter().map(|(r, _)| variant_name(r)).collect();
    assert_eq!(covered, names_that_serde_accepts());
    assert_eq!(covered.len(), 31);
}

#[test]
fn internal_and_retired_requests_do_not_deserialize() {
    let attempts = [
        json!({"RecordGate": {"gate_id": "G1", "status": "Pass", "evidence_summary": "", "detail": ""}}),
        json!({"ConfirmRelease": {"lease_id": "a", "confirmed_wall_s": 1}}),
        json!({"FinalizeSettlement": {"lease_id": "a"}}),
        json!({"RecordBalanceRefresh": {"balance_mcu": 1, "observed_wall_s": 1, "oldest_tranche_age_days": 1}}),
        json!({"RequestLease": {"owner_id": "vox", "accelerator": "L4Ada", "ttl_s": 1, "job_label": ""}}),
        json!({"RequestStop": {"lease_id": null, "reason": ""}}),
        json!({"StopTargets": {"lease_ids": [], "reason": ""}}),
        json!({"RecordGateEvidence": {"gate_id": "G1"}}),
        json!({"RecordVerifiedColabCheck": {"profile_id": "per"}}),
        json!({"RecordOperationReceipt": {"lease_id": "a"}}),
        json!({"RecordRuntimeObserved": {"lease_id": "a"}}),
        json!({"MarkAmbiguousCreate": {"lease_id": "a"}}),
    ];
    for attempt in attempts {
        let error = serde_json::from_value::<PublicIpcRequest>(attempt.clone())
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown variant"), "{attempt}: {error}");
        let envelope = json!({
            "protocol_version": 4, "idempotency_key": "k", "caller": "c",
            "human_auth": null, "request": attempt
        });
        assert!(serde_json::from_value::<PublicIpcEnvelope>(envelope).is_err());
    }
}

fn round_trip<T>(value: &T)
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let json = serde_json::to_string(value).unwrap();
    assert_eq!(&serde_json::from_str::<T>(&json).unwrap(), value);
    let frame = encode_postcard_frame(value).unwrap();
    assert_eq!(&decode_postcard_payload::<T>(&frame[6..]).unwrap(), value);
}

#[test]
fn every_request_survives_json_and_postcard() {
    for (request, _) in every_request() {
        round_trip(&PublicIpcEnvelope {
            protocol_version: PROTOCOL_VERSION_V4,
            idempotency_key: s("k"),
            caller: s("c"),
            human_auth: None,
            request,
        });
    }
}

#[test]
fn every_response_payload_survives_json_and_postcard() {
    let decision = RuntimeAdmissionDecision {
        allowed: false,
        effective_tail_s: Seconds(5_400),
        proposed_reserved_mcu: MilliCu(1),
        combined_rate_mcu_h: MilliCu(2),
        remaining_rate_capacity_mcu_h: MilliCu(3),
        overrun_exposure_mcu: MilliCu(4),
        required_floor_mcu: MilliCu(5),
        projected_post_admission_mcu: MilliCu(-6),
        projected_worst_case_after_overrun_mcu: MilliCu(7),
        reasons: vec![ultra_domain::AdmissionBlockReason::UnsupportedHardware {
            hardware_key: s("VARIANT_GPU/H100/SHAPE_STANDARD"),
        }],
    };
    let public: PublicSnapshot =
        serde_json::from_str(include_str!("../../fixtures/v4_public_snapshot.json")).unwrap();
    let payloads = vec![
        PublicIpcPayload::Pong {
            daemon_pid: 1,
            daemon_instance_id: u64::MAX,
            ledger_version: 6,
            protocol_version: PROTOCOL_VERSION_V4,
        },
        PublicIpcPayload::PublicSnapshot(Box::new(public)),
        PublicIpcPayload::ApprovalIssued(ApprovalSummaryView {
            approval_id: s("a"),
            kind: ApprovalKind::Calibration,
            profile_id: s("lsc"),
            owner_id: s("vox"),
            hardware_key: s("VARIANT_GPU/H100/SHAPE_STANDARD"),
            max_ttl_s: Seconds(900),
            max_reservation_mcu: MilliCu(31_500),
            expires_wall_s: 1,
            consumed_by_lease_id: None,
            diagnostic_sha256: Some(s(CALIBRATION_SHA256)),
        }),
        PublicIpcPayload::ApprovalIssued(ApprovalSummaryView {
            approval_id: s("b"),
            kind: ApprovalKind::Runtime,
            profile_id: s("per"),
            owner_id: s("ultra-cockpit"),
            hardware_key: s("VARIANT_GPU/L4/SHAPE_STANDARD"),
            max_ttl_s: Seconds(7_200),
            max_reservation_mcu: MilliCu(10_990),
            expires_wall_s: 2,
            consumed_by_lease_id: None,
            diagnostic_sha256: None,
        }),
        PublicIpcPayload::RuntimeAdmitted {
            lease_id: s("a"),
            decision: decision.clone(),
        },
        PublicIpcPayload::RuntimeRejected { decision },
        PublicIpcPayload::StopAccepted {
            outcome: KillOutcome::StopRequested,
            affected_lease_ids: vec![s("a")],
            outbox_ids: vec![1],
        },
        PublicIpcPayload::ConnectionReady(RuntimeConnectionView {
            loopback_url: s("http://127.0.0.1:49152/"),
            local_session_id: s("session"),
        }),
        PublicIpcPayload::SearchResults(vec![]),
        PublicIpcPayload::Ack { message: s("m") },
        PublicIpcPayload::Error {
            code: s("c"),
            message: s("m"),
        },
        PublicIpcPayload::GceApprovalIssued(GceApprovalSummaryView {
            approval_id: s("gce-app-1"),
            profile_id: s("per"),
            owner_id: s("RedOrca"),
            project_id: s("my-ai-searcher-1681174227601"),
            zone: s("us-central1-a"),
            machine_type: s("e2-standard-8"),
            bundle_sha256: s("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
            bootstrap_sha256: s("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            max_ttl_s: Seconds(3_600),
            max_reservation_uusd: MicroUsd(341_250),
            expires_wall_s: 1_797_000_900,
            consumed_by_lease_id: None,
        }),
        PublicIpcPayload::GceBuildAdmitted {
            lease_id: s("gce-1"),
            decision: ultra_domain::GceAdmissionDecision {
                allowed: true,
                hourly_rate_uusd: MicroUsd(315_000),
                reserved_uusd: MicroUsd(341_250),
                projected_monthly_uusd: MicroUsd(2_472_952),
                projected_hourly_uusd: MicroUsd(315_000),
                reasons: vec![],
            },
        },
        PublicIpcPayload::GceBuildRejected {
            decision: ultra_domain::GceAdmissionDecision {
                allowed: false,
                hourly_rate_uusd: MicroUsd(315_000),
                reserved_uusd: MicroUsd(341_250),
                projected_monthly_uusd: MicroUsd(3_500_000),
                projected_hourly_uusd: MicroUsd(600_000),
                reasons: vec![ultra_domain::GceAdmissionBlockReason::ApprovalMissing],
            },
        },
        PublicIpcPayload::GceStatus(GceStatusView {
            gce_leases: vec![GceLeaseView {
                lease_id: s("gce-1"),
                profile_id: s("per"),
                owner_id: s("RedOrca"),
                build_id: s("b1"),
                instance_name: s("redorca-iso-b1"),
                numeric_instance_id: Some(s("777")),
                project_id: s("my-ai-searcher-1681174227601"),
                zone: s("us-central1-a"),
                machine_type: s("e2-standard-8"),
                disk_size_gb: 60,
                state: ultra_domain::GceLeaseState::Running,
                sleep_policy: SleepPolicy::StopOnSleep,
                hourly_rate_uusd: MicroUsd(315_000),
                reserved_uusd: MicroUsd(341_250),
                settled_uusd: None,
                ttl_s: Seconds(3_600),
                tail_s: Seconds(300),
                created_wall_s: 1_797_000_000,
                deadline_wall_s: Some(1_797_003_600),
                stop_requested_wall_s: None,
                release_confirmed_wall_s: None,
                output_manifest_uri: s(
                    "gs://my-ai-searcher-1681174227601-batch-processing/redorca/builds/b1/manifest.json",
                ),
                last_error: None,
            }],
            pending_gce_approvals: vec![],
            open_count: 1,
        }),
    ];
    for payload in payloads {
        round_trip(&PublicIpcResponse {
            protocol_version: PROTOCOL_VERSION_V4,
            ok: true,
            idempotency_key: s("k"),
            payload,
        });
    }
}

#[test]
fn a_full_snapshot_payload_survives_both_wires() {
    let engine_free = json!({
        "protocol_version": 3, "snapshot_seq": 1, "captured_wall_s": 1, "ledger_age_s": 0,
        "daemon_connected": true, "reconciliation_pending": false, "admission_state": "Hold",
        "admission_reason": "", "mac_binding_status": "", "colab_socket_evidence": "Pass",
        "colab_socket_detail": "", "active_leases": [], "combined_rate_mcu_h": 0,
        "max_combined_rate_mcu_h": 0, "outbox_pending": [],
        "settlement": {"label": "", "cooldown_remaining_s": null, "awaiting_balance_refresh": false},
        "allowances": {
            "colab_available_mcu": 0, "colab_active_cap_mcu": 0, "colab_floor_mcu": 0,
            "colab_day83_unlocked": false, "oldest_tranche_age_days": 0, "gcp_spent_uusd": 0,
            "gcp_active_cap_uusd": 0, "gcp_hourly_uusd": 0, "gcp_hourly_stop_uusd": 0,
            "flow_video_used": 0, "flow_video_cap": 0, "flow_music_used": 0, "flow_music_cap": 0,
            "coding_window_label": "", "jules_deadline_note": null
        },
        "owners": [], "gates": [], "bench_receipts": [],
        "doctor": {"checked_wall_s": 0, "all_passed": true, "mac_loopback_ok": true, "checks": []},
        "recent_events": [], "search_results": [], "search_query": "",
        "diagnostics_latency_ms_tenths": 0
    });
    let snapshot: CockpitSnapshot = serde_json::from_value(engine_free).unwrap();
    round_trip(&PublicIpcPayload::Snapshot(Arc::new(snapshot)));
}

#[test]
fn canonical_json_is_sorted_compact_and_without_nulls() {
    let request = PublicIpcRequest::RequestRuntime(lease_request());
    assert_eq!(
        String::from_utf8(request.canonical_json().unwrap()).unwrap(),
        concat!(
            r#"{"RequestRuntime":{"approval_id":"approval-1","#,
            r#""hardware_key":"VARIANT_GPU/L4/SHAPE_STANDARD","job_label":"smoke","#,
            r#""owner_id":"vox","profile_id":"per","sleep_policy":"StopOnSleep","ttl_s":3600,"#,
            r#""workload":"InteractiveCompute"}}"#
        )
    );
    assert_eq!(
        PublicIpcRequest::Ping.canonical_json().unwrap(),
        b"\"Ping\""
    );

    let escaped = PublicIpcRequest::ClearReconciliation {
        note: s("a\"b\\c\n/é"),
    };
    assert_eq!(
        String::from_utf8(escaped.canonical_json().unwrap()).unwrap(),
        r#"{"ClearReconciliation":{"note":"a\"b\\c\n/é"}}"#
    );
}

#[test]
fn canonical_hash_is_stable_and_changes_with_every_part_of_the_request() {
    let approval = PublicIpcRequest::ApproveCalibration(calibration_approval());
    assert_eq!(
        approval.canonical_request_hash().unwrap(),
        CALIBRATION_SHA256
    );
    assert_eq!(
        approval.clone().canonical_request_hash().unwrap(),
        CALIBRATION_SHA256
    );

    let mut changes: Vec<CalibrationApprovalRequest> = vec![calibration_approval(); 7];
    changes[0].profile_id = s("per");
    changes[1].owner_id = s("other");
    changes[2].hardware_key = s("VARIANT_GPU/L4/SHAPE_STANDARD");
    changes[3].diagnostic_sha256 = s("00");
    changes[4].max_ttl_s = Seconds(901);
    changes[5].max_reservation_mcu = MilliCu(31_501);
    changes[6].expires_wall_s += 1;
    for changed in changes {
        let hash = PublicIpcRequest::ApproveCalibration(changed)
            .canonical_request_hash()
            .unwrap();
        assert_ne!(hash, CALIBRATION_SHA256);
    }

    let hashes: BTreeSet<String> = every_request()
        .iter()
        .map(|(r, _)| r.canonical_request_hash().unwrap())
        .collect();
    assert_eq!(hashes.len(), every_request().len());

    // List order is part of the request.
    let stop = |ids: [&str; 2]| {
        PublicIpcRequest::StopSelected {
            lease_ids: ids.map(s).to_vec(),
            reason: s("r"),
        }
        .canonical_request_hash()
        .unwrap()
    };
    assert_ne!(stop(["a", "b"]), stop(["b", "a"]));
}

/// The fixture decodes, and encodes again to the same JSON: no field is lost, renamed or added.
fn golden<T: Serialize + DeserializeOwned>(fixture: &str) -> T {
    let expected: Value = serde_json::from_str(fixture).unwrap();
    let typed: T = serde_json::from_str(fixture).unwrap();
    assert_eq!(serde_json::to_value(&typed).unwrap(), expected);
    typed
}

#[test]
fn envelope_fixture_binds_the_human_proof_to_its_request() {
    let envelope: PublicIpcEnvelope = golden(ENVELOPE);
    assert_eq!(envelope.protocol_version, PROTOCOL_VERSION_V4);
    assert_eq!(envelope.request.tier(), IpcTier::HumanGated);
    assert_eq!(
        envelope
            .human_auth
            .as_ref()
            .unwrap()
            .canonical_request_sha256,
        envelope.request.canonical_request_hash().unwrap()
    );
}

/// Swift builds the same request and must get this hash. The request has both forms of an
/// optional field: a value, and `null`, which canonical JSON omits.
#[test]
fn upsert_account_fixture_hashes_without_its_null_fields() {
    let envelope: PublicIpcEnvelope = golden(UPSERT_ACCOUNT);
    let PublicIpcRequest::UpsertAccount(account) = &envelope.request else {
        panic!("{:?}", envelope.request);
    };
    assert_eq!(
        account.gcp_project_id.as_deref(),
        Some("synthetic-project-lsc")
    );
    assert_eq!(account.gcloud_config.as_deref(), Some("lsc"));
    assert_eq!(account.bq_billing_table, None);
    assert_eq!(account.adc_credentials_path, None);

    let canonical = String::from_utf8(envelope.request.canonical_json().unwrap()).unwrap();
    assert_eq!(
        canonical,
        concat!(
            r#"{"UpsertAccount":{"alias":"LSC work","colab_auth":"adc","enabled":true,"#,
            r#""gcloud_config":"lsc","gcp_project_id":"synthetic-project-lsc","#,
            r#""keychain_account":"lsc","keychain_service":"ultra-cockpit.colab","#,
            r#""profile_id":"lsc","short_code":"LSC"}}"#
        )
    );
    const SHA256: &str = "828a7b7c3e3b4b4c5dcdb865dfe6a4e2e72c77f650c3eed68f29f8341e5f73c6";
    assert_eq!(envelope.request.canonical_request_hash().unwrap(), SHA256);
    assert_eq!(
        envelope.human_auth.unwrap().canonical_request_sha256,
        SHA256
    );
    assert_eq!(envelope.request.tier(), IpcTier::HumanGated);
}

#[test]
fn voided_lease_fixture_keeps_unknown_hardware() {
    let lease: RuntimeLeaseV4View = golden(VOIDED_LEASE);
    assert_eq!(lease.state, LeaseState::Voided);
    let key = HardwareSpecKey::parse_canonical(&lease.hardware_key).unwrap();
    assert_eq!(key.to_accelerator(), None);
    round_trip(&lease);

    let item = HardwareCatalogItemView::from(&HardwareCatalogEntry::new(key, true, None, None));
    assert_eq!(item.hardware_key, lease.hardware_key);
    assert!(!item.allocatable);
    round_trip(&item);
}

#[test]
fn stop_timeline_fixture_has_no_event_for_an_unobserved_stage() {
    let timeline: StopTimelineView = golden(STOP_TIMELINE);
    assert!(timeline.provider_acceptance_not_observed);
    assert!(
        timeline
            .events
            .iter()
            .all(|e| e.stage != StopStage::ProviderAccepted)
    );
    assert!(timeline.events.is_sorted_by_key(|e| e.stage));
    assert_eq!(
        serde_json::to_value(StopStage::ALL).unwrap(),
        json!([
            "StopRequested",
            "StopRecorded",
            "ProviderAccepted",
            "RemovalConfirmed",
            "PostCooldownObserved",
            "SettlementResolved"
        ])
    );
    round_trip(&timeline);
}

#[test]
fn connection_view_carries_only_local_data() {
    let view = RuntimeConnectionView {
        loopback_url: s("http://127.0.0.1:49152/"),
        local_session_id: s("session"),
    };
    let value = serde_json::to_value(&view).unwrap();
    let keys: Vec<&String> = value.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["local_session_id", "loopback_url"]);
}

#[test]
fn remaining_release_2_views_round_trip() {
    round_trip(&SettlementRecordView {
        settlement_id: s("s"),
        lease_id: s("l"),
        profile_id: s("per"),
        owner_id: s("vox"),
        reserved_mcu: MilliCu(10),
        estimated_mcu: MilliCu(9),
        observed_delta_mcu: None,
        settled_mcu: MilliCu(0),
        unresolved_mcu: MilliCu(9),
        unattributed_mcu: MilliCu(0),
        resolved_wall_s: None,
    });
    round_trip(&OwnerMonthlyUsageView {
        owner_id: s("vox"),
        month: s("2026-12"),
        colab_settled_mcu: MilliCu(1),
        colab_reserved_mcu: MilliCu(2),
        colab_unresolved_mcu: MilliCu(3),
        colab_limit_mcu: MilliCu(10),
        colab_remaining_mcu: MilliCu(4),
    });
    round_trip(&IpcTier::ReadOnly);
}

#[test]
fn approve_gce_build_canonical_hash_matches_swift() {
    let request = PublicIpcRequest::ApproveGceBuild(sample_gce_approval());
    let canonical = String::from_utf8(request.canonical_json().unwrap()).unwrap();
    assert_eq!(
        canonical,
        concat!(
            r#"{"ApproveGceBuild":{"expires_wall_s":1797000900,"#,
            r#""max_reservation_uusd":341250,"max_ttl_s":3600,"#,
            r#""spec":{"bootstrap_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","#,
            r#""bundle_gcs_uri":"gs://my-ai-searcher-1681174227601-batch-processing/redorca/bundles/b1.tar.gz","#,
            r#""bundle_generation":"1700000000001","#,
            r#""bundle_sha256":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","#,
            r#""disk_size_gb":60,"machine_type":"e2-standard-8","#,
            r#""network":"global/networks/default","#,
            r#""output_gcs_prefix":"gs://my-ai-searcher-1681174227601-batch-processing/redorca/builds","#,
            r#""owner_id":"RedOrca","profile_id":"per","#,
            r#""project_id":"my-ai-searcher-1681174227601","#,
            r#""provisioning_model":"Standard","#,
            r#""service_account":"redorca-iso-builder@my-ai-searcher-1681174227601.iam.gserviceaccount.com","#,
            r#""sleep_policy":"StopOnSleep","#,
            r#""vm_image":"projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64","#,
            r#""zone":"us-central1-a"}}}"#
        )
    );
    assert_eq!(
        request.canonical_request_hash().unwrap(),
        "a68020025fbd9b1883d1978d069c20ad1b88e4e2238c27e74f33830e581751f6"
    );
}
