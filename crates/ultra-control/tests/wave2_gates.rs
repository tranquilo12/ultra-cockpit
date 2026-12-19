//! Offline integration tests for Wave 2 safety gates (`G2` signal probe and `G3` idle cutoff).

mod common;

use common::{Harness, L4, OWNER, PROFILE, START_CU, admitted, ledger, seed_l4_eligibility};
use ultra_contract::{
    CalibrationApprovalRequest, G3_IDLE_CUTOFF_JOB_LABEL, GateStatus, PublicIpcPayload,
    PublicIpcRequest, RuntimeApprovalRequest, RuntimeLeaseRequest,
};
use ultra_control::orchestrator::ABSENT_CHECK_SPACING_S;
use ultra_domain::{LeaseState, MilliCu, Seconds, SleepPolicy, WorkloadProfile};
use ultra_provider::canonical_g2_signal_probe_sha256;
use ultra_provider::simulator::{G2_FAIL_REPORT, G2_PASS_REPORT, G4_PASS_REPORT, KernelScript};
use ultra_store::GATE_POLICY_REV;

fn latest_gate_row(harness: &Harness, gate_id: &str) -> Option<(String, String, String)> {
    let writer = ledger(harness);
    writer
        .raw_connection()
        .query_row(
            "SELECT status, source, evidence_summary
             FROM account_gate_audit_seq
             WHERE profile_id = ?1 AND gate_id = ?2
             ORDER BY seq DESC LIMIT 1",
            [PROFILE, gate_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok()
}

fn gate_is_current(harness: &Harness, gate_id: &str, hardware_key: Option<&str>) -> bool {
    let writer = ledger(harness);
    let subject = common::verified_subject(&writer);
    writer
        .is_gate_current_v6(
            PROFILE,
            gate_id,
            &subject,
            hardware_key,
            None,
            GATE_POLICY_REV,
            harness.now(),
        )
        .unwrap()
}

async fn approve_and_start_g2(harness: &Harness) -> String {
    let sha = canonical_g2_signal_probe_sha256();
    let approved = harness
        .send(PublicIpcRequest::ApproveCalibration(
            CalibrationApprovalRequest {
                profile_id: PROFILE.into(),
                owner_id: OWNER.into(),
                hardware_key: L4.into(),
                diagnostic_sha256: sha.clone(),
                max_ttl_s: Seconds(600),
                max_reservation_mcu: MilliCu(30_000),
                expires_wall_s: harness.now() + 3_600,
            },
        ))
        .await;
    let PublicIpcPayload::ApprovalIssued(view) = approved.payload else {
        panic!("expected ApprovalIssued, got {:?}", approved.payload);
    };
    assert_eq!(view.diagnostic_sha256.as_deref(), Some(sha.as_str()));
    assert!(
        harness
            .snapshot()
            .pending_approvals
            .iter()
            .any(|a| a.approval_id == view.approval_id
                && a.diagnostic_sha256.as_deref() == Some(sha.as_str()))
    );
    admitted(
        harness
            .send(PublicIpcRequest::StartCalibration {
                approval_id: view.approval_id,
                profile_id: PROFILE.into(),
                ttl_s: Seconds(600),
                diagnostic_sha256: sha,
            })
            .await,
    )
}

async fn active_g3_lease(harness: &Harness) -> String {
    harness
        .sim
        .set_kernel_script(KernelScript::Report(G4_PASS_REPORT.into()));
    let approval = harness
        .send(PublicIpcRequest::ApproveRuntime(RuntimeApprovalRequest {
            profile_id: PROFILE.into(),
            owner_id: OWNER.into(),
            hardware_key: L4.into(),
            workload: WorkloadProfile::InteractiveCompute,
            sleep_policy: SleepPolicy::StopOnSleep,
            max_ttl_s: Seconds(7_200),
            max_reservation_mcu: MilliCu(30_000),
            expires_wall_s: harness.now() + 3_600,
        }))
        .await;
    let PublicIpcPayload::ApprovalIssued(view) = approval.payload else {
        panic!("expected ApprovalIssued, got {:?}", approval.payload);
    };
    let lease = admitted(
        harness
            .send(PublicIpcRequest::RequestRuntime(RuntimeLeaseRequest {
                profile_id: PROFILE.into(),
                owner_id: OWNER.into(),
                hardware_key: L4.into(),
                workload: WorkloadProfile::InteractiveCompute,
                sleep_policy: SleepPolicy::StopOnSleep,
                ttl_s: Seconds(7_200),
                tail_s: None,
                job_label: G3_IDLE_CUTOFF_JOB_LABEL.into(),
                approval_id: Some(view.approval_id),
                replacing_lease_id: None,
            }))
            .await,
    );
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    lease
}

#[tokio::test]
async fn g2_signal_probe_passes_records_v6_gate_and_stops_independently() {
    let mut harness = Harness::start().await;
    harness.with_ledger(seed_l4_eligibility).await;
    harness
        .sim
        .set_kernel_script(KernelScript::Report(G2_PASS_REPORT.into()));

    let lease = approve_and_start_g2(&harness).await;
    harness.orchestrator().step().await;

    let (status, source, summary) = latest_gate_row(&harness, "G2").expect("G2 gate recorded");
    assert_eq!(status, GateStatus::Pass.as_str());
    assert_eq!(source, "CALIBRATION_EXECUTOR");
    assert!(summary.contains("SIGSTOP state=T"), "{summary}");
    assert!(gate_is_current(&harness, "G2", None));
    assert_eq!(harness.sim.open_kernels(), 0);
    assert!(
        ledger(&harness)
            .runtime_lease(&lease)
            .unwrap()
            .stop_requested_wall_s
            .is_some(),
        "G2 must request stop immediately after recording evidence"
    );

    assert_eq!(harness.stop_worker().step().await, None);
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    assert!(harness.sim.runtime_names().is_empty());
    assert!(gate_is_current(&harness, "G1", Some(L4)));

    harness.sim.set_usage(START_CU - 0.1, 0.0, 0);
    harness.clock.advance(1_201);
    assert_eq!(harness.settle().await, vec![lease.clone()]);
    assert_eq!(
        ledger(&harness).runtime_lease(&lease).unwrap().state,
        LeaseState::Released
    );
    harness.daemon.shutdown().await;
}

#[tokio::test]
async fn g2_signal_probe_failure_records_fail_and_stops() {
    let mut harness = Harness::start().await;
    harness.with_ledger(seed_l4_eligibility).await;
    harness
        .sim
        .set_kernel_script(KernelScript::Report(G2_FAIL_REPORT.into()));

    let lease = approve_and_start_g2(&harness).await;
    harness.orchestrator().step().await;

    let (status, source, summary) = latest_gate_row(&harness, "G2").expect("G2 gate recorded");
    assert_eq!(status, GateStatus::Fail.as_str());
    assert_eq!(source, "CALIBRATION_EXECUTOR");
    assert!(summary.starts_with("G2 failed:"), "{summary}");
    assert!(!gate_is_current(&harness, "G2", None));
    assert!(
        ledger(&harness)
            .runtime_lease(&lease)
            .unwrap()
            .stop_requested_wall_s
            .is_some()
    );

    assert_eq!(harness.stop_worker().step().await, None);
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    harness.daemon.shutdown().await;
}

#[tokio::test]
async fn g3_idle_cutoff_passes_on_natural_provider_absence_and_refuses_attach() {
    let harness = Harness::calibrated().await;
    let lease = active_g3_lease(&harness).await;

    let connect = harness
        .send(PublicIpcRequest::ConnectRuntime {
            lease_id: lease.clone(),
        })
        .await;
    assert!(!connect.ok);
    match connect.payload {
        PublicIpcPayload::Error { message, .. } => {
            assert!(
                message.contains("disabled during the G3 idle-cutoff probe"),
                "{message}"
            );
        }
        other => panic!("expected Error, got {other:?}"),
    }

    let names = harness.sim.runtime_names();
    assert_eq!(names.len(), 1);
    assert!(harness.sim.remove_runtime(&names[0]));

    let mut orchestrator = harness.orchestrator();
    harness.clock.advance(25);
    orchestrator.step().await;
    assert!(
        latest_gate_row(&harness, "G3").is_none(),
        "first absence must not pass G3 before confirmation spacing"
    );

    harness.clock.advance(ABSENT_CHECK_SPACING_S as u64);
    orchestrator.step().await;
    let (status, source, summary) = latest_gate_row(&harness, "G3").expect("G3 gate recorded");
    assert_eq!(status, GateStatus::Pass.as_str());
    assert_eq!(source, "DAEMON_INTERNAL");
    assert!(summary.contains("idle cutoff confirmed"), "{summary}");
    assert!(gate_is_current(&harness, "G3", None));
    assert!(
        ledger(&harness)
            .runtime_lease(&lease)
            .unwrap()
            .stop_requested_wall_s
            .is_some()
    );

    assert_eq!(harness.stop_worker().step().await, None);
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    assert!(
        gate_is_current(&harness, "G1", Some(L4)),
        "404 delete after natural drop must preserve prior G1 pass"
    );
    harness.daemon.shutdown().await;
}

#[tokio::test]
async fn g3_idle_cutoff_fails_when_runtime_survives_full_ttl_deadline() {
    let harness = Harness::calibrated().await;
    let lease = active_g3_lease(&harness).await;

    harness.clock.advance(7_201);
    harness.orchestrator().step().await;

    let (status, source, summary) = latest_gate_row(&harness, "G3").expect("G3 fail recorded");
    assert_eq!(status, GateStatus::Fail.as_str());
    assert_eq!(source, "DAEMON_INTERNAL");
    assert!(summary.contains("survived full 7200s TTL"), "{summary}");
    assert!(!gate_is_current(&harness, "G3", None));
    assert!(
        ledger(&harness)
            .runtime_lease(&lease)
            .unwrap()
            .stop_requested_wall_s
            .is_some()
    );
    harness.daemon.shutdown().await;
}
