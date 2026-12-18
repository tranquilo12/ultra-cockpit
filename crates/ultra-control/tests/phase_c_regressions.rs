//! Regressions for the Phase C council findings. Everything runs offline against the loopback
//! simulator, an in-memory Keychain and a manual clock.

mod common;

use std::time::Duration;

use common::{Harness, L4, OWNER, PROFILE, T0, admitted};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use ultra_contract::{
    AccountReading, ApprovalKind, ColabAuth, ColabCheck, ColabInventory, ColabIssue, ColabStage,
    PublicIpcPayload, PublicIpcRequest, RuntimeApprovalRequest, RuntimeLeaseRequest,
};
use ultra_control::collectors::collect_account;
use ultra_control::orchestrator::{PROBE_WARMUP_WINDOW_S, observe_profile};
use ultra_control::shutdown::{DaemonTasks, drain_and_close};
use ultra_control::stop_worker::run_stop_worker;
use ultra_domain::{
    AdmissionBlockReason, AdmissionPolicy, LeaseState, MilliCu, Seconds, SleepPolicy,
    WorkloadProfile,
};
use ultra_engine::{SleepDetection, SystemClockSource};
use ultra_provider::simulator::{self, Fault, G4_FAIL_REPORT, KernelScript, REFRESH_TOKEN, Route};
use ultra_provider::{DEFAULT_PINNED_RUNTIME_VERSION, Terminator, canonical_c1_diagnostic_sha256};
use ultra_store::{
    LedgerKind, LedgerWriter, NewApproval, ObservedRuntime, OpenMode, ProviderOpKind,
    ProviderOpState, ProviderOperationRecord, RuntimeAdmissionRequest,
};

/// Status and summary of each row of one gate that one lease produced, oldest first.
async fn gate_rows(harness: &mut Harness, gate: &str, lease: &str) -> Vec<(String, String)> {
    let (gate, detail) = (gate.to_string(), format!("lease {lease}"));
    harness
        .with_ledger(move |writer| {
            let mut statement = writer
                .raw_connection()
                .prepare(
                    "SELECT status, evidence_summary FROM account_gate_audit_seq
                     WHERE gate_id = ?1 AND detail = ?2 ORDER BY seq",
                )
                .unwrap();
            statement
                .query_map([&gate, &detail], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        })
        .await
}

fn runtime_of(harness: &Harness, lease: &str) -> String {
    harness.lease(lease).unwrap().runtime_id.unwrap()
}

fn deletes_of(harness: &Harness, runtime: &str) -> usize {
    harness
        .sim
        .requests_for(Route::DeleteRuntime)
        .iter()
        .filter(|r| r.path.ends_with(runtime))
        .count()
}

/// Wait until `ready` is true, at most 5 s.
async fn until(mut ready: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the condition did not become true");
}

// ---------------------------------------------------------------------------
// G1: teardown time and its evidence
// ---------------------------------------------------------------------------

#[tokio::test]
async fn g1_passes_up_to_900_s_from_stop_to_confirmed_removal() {
    for (teardown_s, status) in [(899, "PASS"), (900, "PASS"), (901, "FAIL")] {
        let mut harness = Harness::calibrated().await;
        let lease = harness.active_lease(3_600).await;
        harness.stop(&lease).await;
        harness.clock.advance(teardown_s);
        harness.stop_worker().step().await;
        assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
        assert_eq!(
            gate_rows(&mut harness, "G1", &lease).await,
            [(
                status.to_string(),
                format!("runtime teardown confirmed in {teardown_s}s")
            )]
        );
    }
}

#[tokio::test]
async fn a_delete_that_the_provider_did_not_accept_gives_no_g1_result() {
    for teardown_s in [10, 1_000] {
        let mut harness = Harness::calibrated().await;
        let lease = harness.active_lease(3_600).await;
        // The runtime goes away without a delete of the daemon, so its delete gets a 404.
        let provider = harness.provider();
        let account = harness.snapshot().accounts[0].profile.clone();
        let session = provider.session(&account, None).await.unwrap();
        let name = format!("runtimes/{}", runtime_of(&harness, &lease));
        provider
            .new_terminator()
            .unwrap()
            .delete_runtime(&session, &name)
            .await
            .unwrap();

        harness.stop(&lease).await;
        harness.clock.advance(teardown_s);
        harness.stop_worker().step().await;
        assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
        assert!(harness.timeline(&lease).provider_acceptance_not_observed);
        assert_eq!(gate_rows(&mut harness, "G1", &lease).await, []);
    }
}

#[tokio::test]
async fn a_sleep_during_the_delete_counts_in_the_teardown_and_settlement_keeps_the_failure() {
    let mut harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    harness.clock.advance(700);
    harness.sim.set_usage(742.3, 2.0, 1);
    harness.orchestrator().step().await;
    harness.stop(&lease).await;

    harness.sim.inject_once(
        Route::DeleteRuntime,
        Fault::Delay(Duration::from_millis(600)),
    );
    let clock = harness.clock.clone();
    let mut worker = harness.stop_worker();
    tokio::join!(worker.step(), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        clock.sleep(7_200);
    });
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    // The cooldown starts at the confirmation, not at the start of the attempt.
    assert_eq!(harness.timeline(&lease).cooldown_remaining_s, Some(1_200));
    assert!(!harness.snapshot().accounts[0].g1_passed);

    harness.clock.advance(1_200);
    harness.sim.set_usage(742.2, 0.0, 0);
    assert_eq!(harness.settle().await, std::slice::from_ref(&lease));
    assert!(!harness.snapshot().accounts[0].g1_passed);
    assert_eq!(
        gate_rows(&mut harness, "G1", &lease).await,
        [(
            "FAIL".to_string(),
            "runtime teardown confirmed in 7200s".to_string()
        )]
    );
}

// ---------------------------------------------------------------------------
// G11: burn validation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_production_runtime_that_burns_faster_than_its_plan_is_stopped() {
    // The plan is 2,977 mCU/h: first a live rate, then a balance change over 700 s.
    for (advance_s, balance, rate, burned) in [(20, 742.4, 3.0, 3_000), (700, 741.9, 2.0, 3_086)] {
        let mut harness = Harness::calibrated().await;
        let lease = harness.active_lease(3_600).await;
        harness.clock.advance(advance_s);
        harness.sim.set_usage(balance, rate, 1);
        harness.orchestrator().step().await;
        assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
        assert!(!harness.snapshot().accounts[0].g11_passed);
        assert_eq!(
            gate_rows(&mut harness, "G11", &lease).await,
            [(
                "FAIL".to_string(),
                format!("burned {burned} mCU/h, above the planned 2977 mCU/h")
            )]
        );
    }
}

/// A TPU lease of the same account whose runtime is gone and that waits for its settlement.
fn seed_settling_tpu_lease(writer: &mut LedgerWriter) {
    let subject = writer
        .list_accounts()
        .unwrap()
        .into_iter()
        .find(|a| a.profile_id == PROFILE)
        .and_then(|a| a.verified_subject_id)
        .unwrap();
    writer
        .raw_connection()
        .execute(
            &format!(
                "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator,
                    state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s,
                    release_confirmed_wall_s, job_label, profile_id, verified_subject_id,
                    hardware_key, deadline_wall_s)
                 VALUES ('tpu', 'tpu', '{OWNER}', 'TPU', 'TPU v5e-1', 'SETTLING', 3554, 3600,
                    960, 7000, {}, {T0}, 'test', '{PROFILE}', '{subject}',
                    'VARIANT_TPU/V5E1/SHAPE_STANDARD', {T0})",
                T0 - 600
            ),
            [],
        )
        .unwrap();
}

#[tokio::test]
async fn a_settling_lease_on_the_other_lane_does_not_hide_a_runaway() {
    // A balance change can hold late charges of the settling lease, so only a live rate counts.
    for (balance, rate, stopped) in [(741.9, 2.0, false), (742.4, 3.0, true)] {
        let mut harness = Harness::calibrated().await;
        let lease = harness.active_lease(3_600).await;
        harness.with_ledger(seed_settling_tpu_lease).await;
        harness.clock.advance(700);
        harness.sim.set_usage(balance, rate, 1);
        harness.orchestrator().step().await;
        let expected = if stopped {
            LeaseState::StopRequested
        } else {
            LeaseState::Active
        };
        assert_eq!(harness.state(&lease), Some(expected), "{balance} {rate}");
    }
}

#[tokio::test]
async fn the_time_to_create_a_runtime_does_not_count_for_g11() {
    let mut harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(3_600).await;
    harness
        .sim
        .inject_once(Route::CreateRuntime, Fault::LoseReply);
    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    // The runtime is seen 500 s after the lease, and then runs for 200 s.
    harness.clock.advance(500);
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    harness.clock.advance(200);
    harness.sim.set_usage(742.3, 2.0, 1);
    orchestrator.step().await;
    harness.stop(&lease).await;
    harness.stop_worker().step().await;
    harness.clock.advance(1_200);
    harness.sim.set_usage(742.2, 0.0, 0);
    assert_eq!(harness.settle().await, std::slice::from_ref(&lease));
    assert_eq!(gate_rows(&mut harness, "G11", &lease).await, []);
}

#[tokio::test]
async fn a_deposit_after_a_g11_pass_holds_the_estimate_and_keeps_the_pass() {
    let mut harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    harness.clock.advance(700);
    harness.sim.set_usage(742.3, 2.0, 1);
    harness.orchestrator().step().await;
    harness.stop(&lease).await;
    harness.stop_worker().step().await;
    // A grant arrives in the cooldown, and the last balance is again below the start: the two
    // ends alone would show a use of 300 mCU.
    harness.clock.advance(600);
    harness.sim.set_usage(743.0, 0.0, 0);
    observe_profile(&harness.daemon, PROFILE).await.unwrap();
    harness.clock.advance(600);
    harness.sim.set_usage(742.2, 0.0, 0);
    assert_eq!(harness.settle().await, std::slice::from_ref(&lease));
    let settlement = harness.snapshot().settlements[0].clone();
    assert_eq!(settlement.observed_delta_mcu, Some(MilliCu::ZERO));
    assert_eq!(settlement.settled_mcu, MilliCu::ZERO);
    assert_eq!(settlement.unresolved_mcu, settlement.estimated_mcu);
    // A purchase of units does not cancel the pass that the account holds.
    assert!(harness.snapshot().accounts[0].g11_passed);
    assert_eq!(gate_rows(&mut harness, "G11", &lease).await, []);
    assert_eq!(
        audit_events(&mut harness, "preserving existing G11 pass").await,
        [format!(
            "WARN: INCONCLUSIVE: balance rose during lease {lease}; preserving existing G11 pass"
        )]
    );
}

#[tokio::test]
async fn a_calibration_that_runs_away_is_stopped_at_once() {
    for (rate, assignments, stopped) in [(18.0, 1, false), (18.001, 1, true), (2.0, 2, true)] {
        let harness = Harness::start().await;
        let approval = harness.approve_calibration().await;
        let lease = admitted(harness.start_calibration(&approval).await);
        let mut orchestrator = harness.orchestrator();
        orchestrator.step().await;
        assert_eq!(harness.state(&lease), Some(LeaseState::Active));
        harness.clock.advance(30);
        harness.sim.set_usage(742.4, rate, assignments);
        orchestrator.step().await;
        let expected = if stopped {
            LeaseState::StopRequested
        } else {
            LeaseState::Active
        };
        assert_eq!(
            harness.state(&lease),
            Some(expected),
            "{rate} {assignments}"
        );
    }
}

// ---------------------------------------------------------------------------
// Calibration approval: the stored program hash
// ---------------------------------------------------------------------------

/// A calibration lease as a build with another diagnostic program left it. With
/// `runtime`, its create was sent and the runtime was seen.
fn seed_other_build_calibration(writer: &mut LedgerWriter, runtime: Option<&str>) -> String {
    let subject = writer
        .list_accounts()
        .unwrap()
        .into_iter()
        .find(|a| a.profile_id == PROFILE)
        .and_then(|a| a.verified_subject_id)
        .unwrap();
    let other = "a".repeat(64);
    assert_ne!(other, canonical_c1_diagnostic_sha256());
    writer
        .issue_approval(&NewApproval {
            approval_id: "appr-other-build".into(),
            kind: ApprovalKind::Calibration,
            profile_id: PROFILE.into(),
            verified_subject_id: subject,
            owner_id: OWNER.into(),
            hardware_key: L4.into(),
            workload: WorkloadProfile::Calibration,
            sleep_policy: SleepPolicy::StopOnSleep,
            diagnostic_sha256: Some(other.clone()),
            max_ttl_s: Seconds(1_200),
            max_reservation_mcu: MilliCu(33_000),
            created_wall_s: T0,
            expires_wall_s: T0 + 3_600,
            human_auth_nonce: "nonce-other-build".into(),
            canonical_request_sha256: "c".repeat(64),
        })
        .unwrap();
    let outcome = writer
        .admit_runtime_lease(
            &AdmissionPolicy::default(),
            &RuntimeAdmissionRequest {
                idempotency_key: "other-build".into(),
                lease_id: "lease-other-build".into(),
                profile_id: PROFILE.into(),
                owner_id: OWNER.into(),
                hardware_key: L4.into(),
                workload: WorkloadProfile::Calibration,
                sleep_policy: SleepPolicy::StopOnSleep,
                ttl_s: Seconds(1_200),
                tail_s: None,
                job_label: "calibration C1".into(),
                approval_id: Some("appr-other-build".into()),
                diagnostic_sha256: Some(other),
                replacing_lease_id: None,
                now_wall_s: T0,
                now_monotonic_ns: common::ManualClock::new().sample().monotonic_ns,
            },
        )
        .unwrap();
    let lease = outcome.lease_id.expect("admitted");
    if let Some(runtime) = runtime {
        writer
            .record_provider_operation(&ProviderOperationRecord {
                lease_id: &lease,
                op_kind: ProviderOpKind::Create,
                request_id: "00000000-0000-4000-8000-000000000000",
                runtime_id: runtime,
                operation_name: None,
                state: ProviderOpState::Intent,
                http_status: None,
                wall_s: T0,
            })
            .unwrap();
        writer.begin_create_send(&lease, T0, 0).unwrap();
        writer
            .record_runtime_observed(
                &lease,
                &ObservedRuntime {
                    runtime_id: runtime.into(),
                    hardware_key: L4.into(),
                    image_version: Some("sim-image-1".into()),
                    wall_s: T0,
                    read_removal_seq: 0,
                },
            )
            .unwrap();
    }
    lease
}

#[tokio::test]
async fn after_a_restart_another_stored_program_hash_runs_nothing() {
    // The runtime exists and waits for its diagnostic.
    let runtime = "uc-0123456789abcdef0123456789abcdef";
    let mut harness = Harness::start().await;
    let lease = harness
        .with_ledger(|w| seed_other_build_calibration(w, Some(runtime)))
        .await;
    harness.sim.add_runtime(runtime, "VARIANT_GPU", "L4");
    harness.orchestrator().step().await;
    assert!(harness.sim.executed_code().is_empty());
    assert!(harness.sim.requests_for(Route::CreateKernel).is_empty());
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));

    // Nothing was sent yet: nothing is sent.
    let mut harness = Harness::start().await;
    let lease = harness
        .with_ledger(|w| seed_other_build_calibration(w, None))
        .await;
    harness.orchestrator().step().await;
    assert!(harness.sim.requests_for(Route::CreateRuntime).is_empty());
    assert!(harness.sim.executed_code().is_empty());
    assert_eq!(harness.state(&lease), None, "voided");
}

// ---------------------------------------------------------------------------
// Wake recovery: G4 and the image version
// ---------------------------------------------------------------------------

async fn keep_running_lease(harness: &Harness) -> String {
    let approval = harness
        .send(PublicIpcRequest::ApproveRuntime(RuntimeApprovalRequest {
            profile_id: PROFILE.into(),
            owner_id: OWNER.into(),
            hardware_key: L4.into(),
            workload: WorkloadProfile::InteractiveCompute,
            sleep_policy: SleepPolicy::KeepRunning,
            max_ttl_s: Seconds(3_600),
            max_reservation_mcu: MilliCu(30_000),
            expires_wall_s: harness.now() + 3_600,
        }))
        .await;
    let PublicIpcPayload::ApprovalIssued(view) = approval.payload else {
        panic!("no approval: {approval:?}");
    };
    admitted(
        harness
            .send(PublicIpcRequest::RequestRuntime(RuntimeLeaseRequest {
                profile_id: PROFILE.into(),
                owner_id: OWNER.into(),
                hardware_key: L4.into(),
                workload: WorkloadProfile::InteractiveCompute,
                sleep_policy: SleepPolicy::KeepRunning,
                ttl_s: Seconds(3_600),
                tail_s: None,
                job_label: "keep running".into(),
                approval_id: Some(view.approval_id),
                replacing_lease_id: None,
            }))
            .await,
    )
}

async fn sleep_and_wake(harness: &Harness) {
    harness.clock.sleep(300);
    harness.reaper().step(&harness.daemon).await.unwrap();
}

#[tokio::test]
async fn a_runtime_that_slept_before_its_g4_is_probed_before_it_is_active() {
    for report_passes in [true, false] {
        let harness = Harness::calibrated().await;
        let lease = keep_running_lease(&harness).await;
        harness
            .sim
            .inject_once(Route::CreateKernel, Fault::Unavailable);
        let mut orchestrator = harness.orchestrator();
        orchestrator.step().await;
        assert_eq!(harness.state(&lease), Some(LeaseState::Starting));
        assert!(harness.sim.executed_code().is_empty());

        sleep_and_wake(&harness).await;
        assert_eq!(harness.state(&lease), Some(LeaseState::Unknown));
        if !report_passes {
            harness
                .sim
                .set_kernel_script(KernelScript::Report(G4_FAIL_REPORT.into()));
        }
        orchestrator.step().await;
        assert_eq!(harness.sim.executed_code().len(), 1);
        let expected = if report_passes {
            LeaseState::Active
        } else {
            LeaseState::StopRequested
        };
        assert_eq!(harness.state(&lease), Some(expected));
    }
}

#[tokio::test]
async fn a_wake_probes_again_only_for_a_new_image() {
    for (image, probes) in [("sim-image-1", 1), ("sim-image-2", 2)] {
        let harness = Harness::calibrated().await;
        let lease = keep_running_lease(&harness).await;
        let mut orchestrator = harness.orchestrator();
        orchestrator.step().await;
        assert_eq!(harness.state(&lease), Some(LeaseState::Active));

        harness.sim.set_image_version(image);
        sleep_and_wake(&harness).await;
        orchestrator.step().await;
        assert_eq!(harness.sim.executed_code().len(), probes, "{image}");
        let view = harness.lease(&lease).unwrap();
        assert_eq!(view.state, LeaseState::Active);
        assert_eq!(view.image_version.as_deref(), Some(image));
    }
}

#[tokio::test]
async fn a_proxy_does_not_attach_to_another_image_or_use_an_expired_token() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    harness.sim.set_image_version("sim-image-2");
    let response = harness
        .send(PublicIpcRequest::ConnectRuntime {
            lease_id: lease.clone(),
        })
        .await;
    assert!(!response.ok, "{:?}", response.payload);
    assert_eq!(harness.state(&lease), Some(LeaseState::Unknown));

    // Only a new G4 makes the lease attachable again.
    harness.sim.set_image_version("sim-image-1");
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));

    // Each request of a token with 60 s left refreshes the connection data first.
    harness.sim.set_proxy_expire_wall_s(harness.now() + 60);
    let response = harness
        .send(PublicIpcRequest::ConnectRuntime {
            lease_id: lease.clone(),
        })
        .await;
    let PublicIpcPayload::ConnectionReady(view) = response.payload else {
        panic!("no connection: {response:?}");
    };
    let kernels = || harness.sim.requests_for(Route::CreateKernel).len();
    let post = |url: String| async move {
        reqwest::Client::new()
            .post(format!("{url}/api/kernels"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    };
    let before = kernels();
    assert_eq!(post(view.loopback_url.clone()).await, 201);
    assert_eq!(kernels(), before + 1);

    harness.sim.set_image_version("sim-image-2");
    assert_eq!(
        post(view.loopback_url.clone()).await,
        403,
        "the runtime has another image"
    );

    // That session is closed. In a new one the old token ends, and the new connection data is
    // already expired.
    harness.sim.set_image_version("sim-image-1");
    harness.orchestrator().step().await;
    let response = harness
        .send(PublicIpcRequest::ConnectRuntime { lease_id: lease })
        .await;
    let PublicIpcPayload::ConnectionReady(view) = response.payload else {
        panic!("no connection: {response:?}");
    };
    harness.sim.set_proxy_expire_wall_s(harness.now());
    harness.clock.advance(61);
    let before = kernels();
    assert_eq!(post(view.loopback_url.clone()).await, 502);
    assert_eq!(kernels(), before);
}

#[tokio::test]
async fn an_unfinished_upload_ends_with_its_session() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    let response = harness
        .send(PublicIpcRequest::ConnectRuntime {
            lease_id: lease.clone(),
        })
        .await;
    let PublicIpcPayload::ConnectionReady(view) = response.payload else {
        panic!("no connection: {response:?}");
    };
    let rest = view.loopback_url.strip_prefix("http://").unwrap();
    let (address, path) = rest.split_once('/').unwrap();
    let mut socket = TcpStream::connect(address).await.unwrap();
    let head = format!(
        "POST /{path}/api/kernels HTTP/1.1\r\nHost: {address}\r\nContent-Length: 100\r\n\r\n{{"
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    harness
        .send(PublicIpcRequest::Disconnect {
            lease_id: lease,
            connection_id: None,
        })
        .await;
    let mut reply = [0_u8; 32];
    let read = tokio::time::timeout(Duration::from_secs(5), socket.read(&mut reply))
        .await
        .expect("the request stayed open");
    // A status or a close: each ends the upload.
    let text = String::from_utf8_lossy(&reply[..read.unwrap_or(0)]).into_owned();
    assert!(
        text.is_empty() || text.starts_with("HTTP/1.1 403"),
        "{text}"
    );
}

// ---------------------------------------------------------------------------
// Admission and create transitions
// ---------------------------------------------------------------------------

/// A released lease with 13,000 mCU that no balance reading showed.
fn seed_open_hold(writer: &mut LedgerWriter) {
    let subject = writer
        .list_accounts()
        .unwrap()
        .into_iter()
        .find(|a| a.profile_id == PROFILE)
        .and_then(|a| a.verified_subject_id)
        .unwrap();
    let conn = writer.raw_connection();
    conn.execute(
        &format!(
            "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator, state,
                rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s,
                release_confirmed_wall_s, settled_wall_s, job_label, profile_id,
                verified_subject_id, hardware_key)
             VALUES ('old', 'old', '{OWNER}', 'GPU', 'L4', 'RELEASED', 2977, 3600, 960, 13000,
                {}, {}, {}, 'old', '{PROFILE}', '{subject}', '{L4}')",
            T0 - 10_000,
            T0 - 9_000,
            T0 - 7_000
        ),
        [],
    )
    .unwrap();
    conn.execute(
        &format!(
            "INSERT INTO settlements(settlement_id, lease_id, profile_id, verified_subject_id,
                owner_id, budget_period, reserved_mcu, estimated_mcu, settled_mcu,
                unresolved_mcu, resolution_branch, created_wall_s)
             VALUES ('settle:old', 'old', '{PROFILE}', '{subject}', '{OWNER}', '2026-12',
                13000, 13000, 0, 13000, 'UNRESOLVED_HOLD', {})",
            T0 - 7_000
        ),
        [],
    )
    .unwrap();
}

#[tokio::test]
async fn an_open_hold_lowers_the_projected_balance_below_the_floor() {
    for hold in [false, true] {
        let mut harness = Harness::calibrated().await;
        if hold {
            harness.with_ledger(seed_open_hold).await;
        }
        // 100 CU less the 7,443 mCU reservation is 92,557 mCU, above the 80,000 mCU floor.
        harness.sim.set_usage(100.0, 0.0, 0);
        let approval = harness.approve_runtime(3_600).await;
        let response = harness
            .send(Harness::runtime_request(&approval, 3_600))
            .await;
        match response.payload {
            PublicIpcPayload::RuntimeAdmitted { .. } => assert!(!hold),
            PublicIpcPayload::RuntimeRejected { decision } => {
                assert!(hold, "{:?}", decision.reasons);
                assert!(matches!(
                    decision.reasons[..],
                    [AdmissionBlockReason::ReserveFloorBreached {
                        post_admission_mcu: MilliCu(79_557),
                        ..
                    }]
                ));
            }
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn a_replacement_request_is_refused() {
    let harness = Harness::calibrated().await;
    let approval = harness.approve_runtime(600).await;
    let PublicIpcRequest::RequestRuntime(mut request) = Harness::runtime_request(&approval, 600)
    else {
        unreachable!();
    };
    request.replacing_lease_id = Some("lease-old".into());
    let response = harness
        .send(PublicIpcRequest::RequestRuntime(request))
        .await;
    let PublicIpcPayload::RuntimeRejected { decision } = response.payload else {
        panic!("{response:?}");
    };
    assert_eq!(
        decision.reasons,
        [AdmissionBlockReason::FailoverReplacementUnsupported]
    );
}

#[tokio::test]
async fn a_deadline_that_passes_during_the_sign_in_sends_nothing() {
    let harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(600).await;
    harness.provider().invalidate_session(PROFILE).await;
    harness
        .sim
        .inject_once(Route::Token, Fault::Delay(Duration::from_millis(600)));
    let clock = harness.clock.clone();
    let mut orchestrator = harness.orchestrator();
    tokio::join!(orchestrator.step(), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        clock.advance(600);
    });
    assert!(harness.sim.requests_for(Route::CreateRuntime).is_empty());
    assert_eq!(harness.state(&lease), None, "voided");
}

#[tokio::test]
async fn a_429_without_the_capacity_status_is_not_voided_on_one_empty_list() {
    let harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(3_600).await;
    harness.sim.inject_once(
        Route::CreateRuntime,
        Fault::Reply {
            status: 429,
            body: String::new(),
        },
    );
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Starting));
    assert_eq!(harness.sim.requests_for(Route::CreateRuntime).len(), 1);
}

#[tokio::test]
async fn a_create_operation_without_capacity_keeps_the_approval_and_sends_nothing_again() {
    let harness = Harness::start().await;
    let approval = harness.approve_calibration().await;
    harness.sim.inject_once(
        Route::CreateRuntime,
        Fault::Reply {
            status: 200,
            body: r#"{"name":"operations/create-x"}"#.into(),
        },
    );
    harness.sim.inject(
        Route::GetOperation,
        Fault::Reply {
            status: 200,
            body: r#"{"name":"operations/create-x","done":true,"error":{"code":8}}"#.into(),
        },
    );
    let lease = admitted(harness.start_calibration(&approval).await);
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    assert_eq!(harness.snapshot().pending_approvals.len(), 1);

    harness.stop_worker().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    assert_eq!(harness.snapshot().pending_approvals.len(), 1);
    assert_eq!(harness.sim.requests_for(Route::CreateRuntime).len(), 1);

    harness.clock.advance(1_200);
    assert_eq!(harness.settle().await, [lease]);
    // The same approval serves a new run.
    harness.sim.clear_faults();
    admitted(harness.start_calibration(&approval).await);
}

#[tokio::test]
async fn a_runtime_that_nobody_saw_holds_no_more_than_its_reservation() {
    let harness = Harness::start().await;
    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);
    harness
        .sim
        .inject_once(Route::CreateRuntime, Fault::Disconnect);
    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    for seconds in [181, 20] {
        harness.clock.advance(seconds);
        orchestrator.step().await;
    }
    // The person confirms four hours later.
    harness.clock.advance(4 * 3_600);
    let response = harness
        .send(PublicIpcRequest::ConfirmAmbiguousAbsent {
            lease_id: lease.clone(),
            note: "checked".into(),
        })
        .await;
    assert!(response.ok, "{:?}", response.payload);
    harness.clock.advance(1_200);
    assert_eq!(harness.settle().await, [lease]);
    let settlement = harness.snapshot().settlements[0].clone();
    assert_eq!(settlement.estimated_mcu, MilliCu(33_000));
}

#[tokio::test]
async fn a_removed_runtime_that_appears_again_raises_an_alert_and_is_deleted() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    let runtime = runtime_of(&harness, &lease);
    harness.stop(&lease).await;
    let mut worker = harness.stop_worker();
    worker.step().await;
    harness.clock.advance(1_200);
    assert_eq!(harness.settle().await, std::slice::from_ref(&lease));
    assert_eq!(harness.daemon.open_lease_count().await.unwrap(), 0);

    harness.sim.add_runtime(&runtime, "VARIANT_GPU", "L4");
    observe_profile(&harness.daemon, PROFILE).await.unwrap();
    assert!(
        harness.alert().contains("appeared again"),
        "{}",
        harness.alert()
    );
    // It costs money again, so a shutdown must not report that nothing is open.
    assert_eq!(harness.daemon.open_lease_count().await.unwrap(), 1);
    worker.step().await;
    assert!(harness.sim.runtime_names().is_empty());
    assert_eq!(deletes_of(&harness, &runtime), 2);
    assert!(
        !harness.alert().contains("appeared again"),
        "{}",
        harness.alert()
    );
    assert_eq!(harness.daemon.open_lease_count().await.unwrap(), 0);
    assert_eq!(harness.state(&lease), None, "the lease stays released");
}

#[tokio::test]
async fn an_account_refresh_reads_the_credential_again() {
    let harness = Harness::start().await;
    let reads = harness.keychain.read_count();
    let response = harness
        .send(PublicIpcRequest::RefreshColabAccount {
            profile_id: PROFILE.into(),
        })
        .await;
    assert!(response.ok, "{:?}", response.payload);
    assert!(harness.keychain.read_count() > reads);
}

// ---------------------------------------------------------------------------
// Wake handling in the reaper
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_reaper_acts_on_a_wake_that_the_power_handler_found_first() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    let mut reaper = harness.reaper();
    reaper.step(&harness.daemon).await.unwrap();

    harness.clock.sleep(1_000);
    harness.sim.inject(Route::CcuInfo, Fault::Unavailable);
    // The power handler ticks the clock at the wake.
    harness.daemon.trigger_clock_tick().await.unwrap();
    let detection = reaper.step(&harness.daemon).await.unwrap();
    assert!(matches!(detection, SleepDetection::SleepGapDetected { .. }));
    // 1,000 s without a reading is over the blind limit, but the Mac could not read in them.
    assert!(
        harness
            .lease(&lease)
            .unwrap()
            .stop_requested_wall_s
            .is_none()
    );
    // One interruption counts one time.
    let detection = reaper.step(&harness.daemon).await.unwrap();
    assert!(matches!(detection, SleepDetection::Normal { .. }));
}

#[tokio::test]
async fn an_overdue_lease_is_stopped_before_a_slow_account_read() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(600).await;
    harness.clock.sleep(700);
    harness
        .sim
        .inject_once(Route::CcuInfo, Fault::Delay(Duration::from_secs(30)));
    let mut reaper = harness.reaper();
    let cut = tokio::time::timeout(Duration::from_secs(1), reaper.step(&harness.daemon)).await;
    assert!(cut.is_err(), "the account read is still open");
    assert!(
        harness
            .lease(&lease)
            .unwrap()
            .stop_requested_wall_s
            .is_some()
    );
}

// ---------------------------------------------------------------------------
// Stop worker: no head-of-line delay
// ---------------------------------------------------------------------------

/// An `ACTIVE` TPU lease with a seen runtime, beside the GPU lease of the test.
fn seed_tpu_lease(writer: &mut LedgerWriter, runtime: &str) {
    let subject = writer
        .list_accounts()
        .unwrap()
        .into_iter()
        .find(|a| a.profile_id == PROFILE)
        .and_then(|a| a.verified_subject_id)
        .unwrap();
    writer
        .raw_connection()
        .execute(
            &format!(
                "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator,
                    state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s,
                    job_label, profile_id, verified_subject_id, hardware_key, deadline_wall_s)
                 VALUES ('tpu', 'tpu', '{OWNER}', 'TPU', 'TPU v5e-1', 'RESERVED', 3554, 3600,
                    960, 7000, {T0}, 'test', '{PROFILE}', '{subject}',
                    'VARIANT_TPU/V5E1/SHAPE_STANDARD', {})",
                T0 + 3_600
            ),
            [],
        )
        .unwrap();
    writer
        .record_provider_operation(&ProviderOperationRecord {
            lease_id: "tpu",
            op_kind: ProviderOpKind::Create,
            request_id: "00000000-0000-4000-8000-000000000001",
            runtime_id: runtime,
            operation_name: None,
            state: ProviderOpState::Intent,
            http_status: None,
            wall_s: T0,
        })
        .unwrap();
    writer.begin_create_send("tpu", T0, 0).unwrap();
    writer
        .record_runtime_observed(
            "tpu",
            &ObservedRuntime {
                runtime_id: runtime.into(),
                hardware_key: "VARIANT_TPU/V5E1/SHAPE_STANDARD".into(),
                image_version: Some("sim-image-1".into()),
                wall_s: T0,
                read_removal_seq: 0,
            },
        )
        .unwrap();
}

const TPU_RUNTIME: &str = "uc-fedcba9876543210fedcba9876543210";

/// A GPU lease and a TPU lease, both with a runtime in the simulator.
async fn two_runtimes() -> (Harness, String, String) {
    let mut harness = Harness::calibrated().await;
    let gpu = harness.active_lease(3_600).await;
    harness
        .with_ledger(|w| seed_tpu_lease(w, TPU_RUNTIME))
        .await;
    harness.sim.add_runtime(TPU_RUNTIME, "VARIANT_TPU", "V5E1");
    let runtime = runtime_of(&harness, &gpu);
    (harness, gpu, runtime)
}

#[tokio::test]
async fn a_slow_absence_check_does_not_delay_another_delete() {
    let (harness, gpu, gpu_runtime) = two_runtimes().await;
    harness
        .send(PublicIpcRequest::StopSelected {
            lease_ids: vec![gpu, "tpu".into()],
            reason: "test".into(),
        })
        .await;
    harness
        .sim
        .inject_once(Route::ListRuntimes, Fault::Delay(Duration::from_secs(30)));
    let mut worker = harness.stop_worker();
    let cut = tokio::time::timeout(Duration::from_secs(2), worker.step()).await;
    assert!(cut.is_err(), "one inventory is still open");
    assert_eq!(deletes_of(&harness, &gpu_runtime), 1);
    assert_eq!(deletes_of(&harness, TPU_RUNTIME), 1);
}

#[tokio::test]
async fn a_new_stop_keeps_the_backoff_of_each_other_lease() {
    let (harness, gpu, gpu_runtime) = two_runtimes().await;
    // The runtimes stay, so each attempt fails. The manual clock holds each backoff.
    harness.sim.set_delete_ignored(true);
    let (shutdown, receiver) = watch::channel(false);
    let worker = tokio::spawn(run_stop_worker(harness.stop_worker(), receiver));

    harness.stop(&gpu).await;
    until(|| deletes_of(&harness, &gpu_runtime) == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    harness.stop("tpu").await;
    until(|| deletes_of(&harness, TPU_RUNTIME) == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        deletes_of(&harness, &gpu_runtime),
        1,
        "GPU waits out its backoff"
    );

    // A new stop of the same lease does not wait.
    harness.stop(&gpu).await;
    until(|| deletes_of(&harness, &gpu_runtime) == 2).await;
    shutdown.send(true).unwrap();
    worker.await.unwrap();
}

// ---------------------------------------------------------------------------
// Shutdown barrier
// ---------------------------------------------------------------------------

/// Tasks that have nothing to end, for a daemon that only a test calls.
fn idle_tasks() -> DaemonTasks {
    DaemonTasks {
        ipc_shutdown: watch::channel(false).0,
        ipc: tokio::spawn(async {}),
        listeners: Vec::new(),
        worker_shutdown: watch::channel(false).0,
        workers: Vec::new(),
    }
}

fn open_leases(harness: &Harness) -> usize {
    LedgerWriter::open_file_with_kind(
        &harness.db,
        OpenMode::ExistingOnly,
        LedgerKind::Simulation,
        T0,
    )
    .unwrap()
    .runtime_leases()
    .unwrap()
    .len()
}

#[tokio::test]
async fn an_admission_that_meets_the_shutdown_is_counted_or_refused() {
    for delay_ms in [0, 2, 10, 50] {
        let harness = Harness::calibrated().await;
        let approval = harness.approve_runtime(600).await;
        let daemon = harness.daemon.clone();
        let (response, reported) = tokio::join!(
            harness.send(Harness::runtime_request(&approval, 600)),
            async {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                drain_and_close(daemon, idle_tasks()).await
            }
        );
        let left = open_leases(&harness);
        // What the exit code rests on is what the ledger holds.
        assert_eq!(reported, Some(left), "{delay_ms} ms");
        if matches!(response.payload, PublicIpcPayload::RuntimeAdmitted { .. }) {
            assert_eq!(left, 1, "{delay_ms} ms: an admitted lease was not counted");
        }
    }
}

#[tokio::test]
async fn an_admission_that_is_on_its_way_when_the_doors_close_adds_no_lease() {
    let harness = Harness::calibrated().await;
    let approval = harness.approve_runtime(600).await;
    // The admission reads the account first, and admissions close during that read.
    harness
        .sim
        .inject_once(Route::CcuInfo, Fault::Delay(Duration::from_millis(600)));
    let (response, ()) = tokio::join!(
        harness.send(Harness::runtime_request(&approval, 600)),
        async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            harness.daemon.close_admissions();
        }
    );
    assert!(!response.ok);
    let PublicIpcPayload::Error { message, .. } = response.payload else {
        panic!("{:?}", response.payload);
    };
    assert!(message.contains("shutting down"), "{message}");
    assert_eq!(harness.daemon.open_lease_count().await.unwrap(), 0);
}

// ---------------------------------------------------------------------------
// G11: a failure stays, a deposit proves nothing, and shared readings hide no runaway
// ---------------------------------------------------------------------------

/// Summaries of the audit events that hold `needle`.
async fn audit_events(harness: &mut Harness, needle: &str) -> Vec<String> {
    let like = format!("%{needle}%");
    harness
        .with_ledger(move |writer| {
            let mut statement = writer
                .raw_connection()
                .prepare(
                    "SELECT severity || ': ' || summary FROM audit_events WHERE summary LIKE ?1",
                )
                .unwrap();
            statement
                .query_map([&like], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        })
        .await
}

#[tokio::test]
async fn a_deposit_without_an_earlier_g11_pass_records_inconclusive() {
    let mut harness = Harness::start().await;
    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);
    harness.orchestrator().step().await;
    harness.clock.advance(700);
    harness.sim.set_usage(743.0, 2.0, 1);
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    harness.stop(&lease).await;
    harness.stop_worker().step().await;
    harness.clock.advance(1_200);
    harness.sim.set_usage(742.2, 0.0, 0);
    assert_eq!(harness.settle().await, std::slice::from_ref(&lease));

    let settlement = harness.snapshot().settlements[0].clone();
    assert_eq!(settlement.unresolved_mcu, settlement.estimated_mcu);
    assert!(!harness.snapshot().accounts[0].g11_passed);
    assert_eq!(
        gate_rows(&mut harness, "G11", &lease).await,
        [(
            "PENDING".to_string(),
            "INCONCLUSIVE: the balance rose during the sample".to_string()
        )]
    );
}

#[tokio::test]
async fn a_g11_failure_stays_through_a_late_removal_and_the_settlement() {
    // A 60 s teardown, and a Mac that sleeps for two hours before the removal is confirmed.
    for delay_s in [60, 7_200] {
        let mut harness = Harness::calibrated().await;
        let lease = harness.active_lease(3_600).await;
        harness.clock.advance(700);
        harness.sim.set_usage(741.9, 2.0, 1);
        harness.orchestrator().step().await;
        assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
        harness.clock.sleep(delay_s);
        harness.stop_worker().step().await;
        harness.clock.advance(1_200);
        harness.sim.set_usage(741.9, 0.0, 0);
        assert_eq!(harness.settle().await, std::slice::from_ref(&lease));
        assert!(!harness.snapshot().accounts[0].g11_passed, "{delay_s} s");
        assert_eq!(
            gate_rows(&mut harness, "G11", &lease).await,
            [(
                "FAIL".to_string(),
                "burned 3086 mCU/h, above the planned 2977 mCU/h".to_string()
            )],
            "{delay_s} s"
        );
    }
}

#[tokio::test]
async fn one_shared_reading_does_not_hide_a_later_runaway_of_a_single_lease() {
    let mut harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    let mut orchestrator = harness.orchestrator();
    // Another assignment shows one time, at a low rate.
    harness.clock.advance(20);
    harness.sim.set_usage(742.45, 1.0, 2);
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    harness.clock.advance(20);
    harness.sim.set_usage(742.4, 10.0, 1);
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    assert_eq!(
        gate_rows(&mut harness, "G11", &lease).await,
        [(
            "FAIL".to_string(),
            "burned 10000 mCU/h, above the planned 2977 mCU/h".to_string()
        )]
    );
}

#[tokio::test]
async fn two_leases_of_one_account_stop_above_the_sum_of_their_plans() {
    // The plans are 2,977 and 3,554 mCU/h. A third assignment belongs to no lease, so then no
    // rate is a proof about these two.
    for (rate, assignments, stopped) in [
        (6.531, 2, false),
        (6.532, 2, true),
        (60.0, 2, true),
        (60.0, 3, false),
    ] {
        let (harness, gpu, _) = two_runtimes().await;
        harness.clock.advance(1_200);
        harness.sim.set_usage(742.0, rate, assignments);
        harness.orchestrator().step().await;
        let expected = if stopped {
            LeaseState::StopRequested
        } else {
            LeaseState::Active
        };
        assert_eq!(
            harness.state(&gpu),
            Some(expected),
            "{rate} CU/h, {assignments} assignments"
        );
    }
}

#[tokio::test]
async fn a_calibration_stops_when_the_inventory_lists_a_second_runtime() {
    let harness = Harness::start().await;
    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);
    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    harness
        .sim
        .add_runtime("uc-0000000000000000000000000000beef", "VARIANT_GPU", "L4");
    harness.clock.advance(30);
    harness.sim.set_usage(742.4, 2.0, 1);
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
}

#[tokio::test]
async fn a_late_first_sighting_does_not_turn_the_creation_time_into_a_high_rate() {
    let harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(3_600).await;
    harness
        .sim
        .inject_once(Route::CreateRuntime, Fault::LoseReply);
    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    // The runtime burns from its creation, but it is seen 500 s later. The account read fails
    // then, so the newest reading from before the sighting is the one of the admission.
    harness.clock.advance(500);
    harness.sim.inject_once(Route::CcuInfo, Fault::Unavailable);
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    harness.clock.advance(600);
    // 886 mCU is 2,900 mCU/h over 1,100 s, and 5,316 mCU/h over the last 600 s.
    harness.sim.set_usage(741.614, 2.0, 1);
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
}

#[tokio::test]
async fn a_wake_without_a_current_image_version_runs_g4_and_never_activates() {
    let harness = Harness::calibrated().await;
    let lease = keep_running_lease(&harness).await;
    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));

    harness.sim.set_image_version("");
    sleep_and_wake(&harness).await;
    orchestrator.step().await;
    assert_eq!(harness.sim.executed_code().len(), 2, "G4 ran again");
    assert_eq!(harness.state(&lease), Some(LeaseState::Unknown));
    // The third probe without a version stops the runtime.
    orchestrator.step().await;
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
}

#[tokio::test]
async fn refused_deletes_and_a_late_404_record_a_g1_failure() {
    let mut harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    let name = format!("runtimes/{}", runtime_of(&harness, &lease));
    for _ in 0..10 {
        harness
            .sim
            .inject_once(Route::DeleteRuntime, Fault::Unavailable);
    }
    harness.stop(&lease).await;
    let mut worker = harness.stop_worker();
    for _ in 0..10 {
        worker.step().await;
        harness.clock.advance(100);
    }
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));

    // The person deletes the runtime, as the alert says. The next delete then gets a 404.
    let provider = harness.provider();
    let account = harness.snapshot().accounts[0].profile.clone();
    let session = provider.session(&account, None).await.unwrap();
    provider
        .new_terminator()
        .unwrap()
        .delete_runtime(&session, &name)
        .await
        .unwrap();
    worker.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    assert!(!harness.snapshot().accounts[0].g1_passed);
    assert_eq!(
        gate_rows(&mut harness, "G1", &lease).await,
        [(
            "FAIL".to_string(),
            "runtime teardown confirmed in 1000s".to_string()
        )]
    );
}

#[tokio::test]
async fn a_shutdown_right_after_a_slow_release_keeps_the_g1_failure() {
    let mut harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    harness.stop(&lease).await;
    harness.clock.advance(901);
    harness.stop_worker().step().await;
    // `gate_rows` stops the daemon at once and reads the ledger file.
    assert_eq!(
        gate_rows(&mut harness, "G1", &lease).await,
        [(
            "FAIL".to_string(),
            "runtime teardown confirmed in 901s".to_string()
        )]
    );
}

#[tokio::test]
async fn a_capacity_failure_of_the_create_operation_costs_nothing() {
    let harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(3_600).await;
    let operation = |body: &str| Fault::Reply {
        status: 200,
        body: body.into(),
    };
    harness.sim.inject_once(
        Route::CreateRuntime,
        operation(r#"{"name":"operations/create-x"}"#),
    );
    harness.sim.inject_once(
        Route::GetOperation,
        operation(r#"{"name":"operations/create-x"}"#),
    );
    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    // The operation waits for capacity, and then fails with code 8.
    harness.clock.advance(120);
    harness.sim.inject(
        Route::GetOperation,
        operation(r#"{"name":"operations/create-x","done":true,"error":{"code":8}}"#),
    );
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    harness.stop_worker().step().await;
    harness.clock.advance(1_200);
    assert_eq!(harness.settle().await, std::slice::from_ref(&lease));

    let settlement = harness.snapshot().settlements[0].clone();
    assert_eq!(settlement.estimated_mcu, MilliCu::ZERO);
    assert_eq!(settlement.unresolved_mcu, MilliCu::ZERO);
}

// ---------------------------------------------------------------------------
// Runtimes that appear again
// ---------------------------------------------------------------------------

/// A released, not yet settled L4 lease and the ID of its removed runtime.
async fn settling_lease(harness: &Harness) -> (String, String) {
    let lease = harness.active_lease(3_600).await;
    let runtime = runtime_of(harness, &lease);
    harness.stop(&lease).await;
    harness.stop_worker().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    (lease, runtime)
}

/// The runtime ID that the first create request named.
fn created_runtime(harness: &Harness) -> String {
    harness.sim.requests_for(Route::CreateRuntime)[0]
        .query
        .split('&')
        .find_map(|pair| pair.strip_prefix("runtimeId="))
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn a_settlement_waits_for_a_reappeared_runtime_and_a_new_cooldown() {
    let harness = Harness::calibrated().await;
    let (lease, runtime) = settling_lease(&harness).await;
    harness.clock.advance(600);
    harness.sim.add_runtime(&runtime, "VARIANT_GPU", "L4");
    observe_profile(&harness.daemon, PROFILE).await.unwrap();

    // The first cooldown is over, and the runtime is still there.
    harness.clock.advance(600);
    assert_eq!(harness.settle().await, Vec::<String>::new());
    harness.stop_worker().step().await;
    assert!(harness.sim.runtime_names().is_empty());
    // The removal starts the cooldown again.
    harness.clock.advance(1_199);
    assert_eq!(harness.settle().await, Vec::<String>::new());
    harness.clock.advance(1);
    assert_eq!(harness.settle().await, std::slice::from_ref(&lease));
}

#[tokio::test]
async fn a_read_that_started_before_the_removal_reports_no_reappearance() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    harness.stop(&lease).await;
    harness.clock.advance(1);

    // The four reads of a check run together. The inventory of this one lists the runtime, and
    // its removal is confirmed while the usage read is still open.
    harness
        .sim
        .inject_once(Route::CcuInfo, Fault::Delay(Duration::from_millis(600)));
    let mut worker = harness.stop_worker();
    let (read, ()) = tokio::join!(observe_profile(&harness.daemon, PROFILE), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        harness.clock.advance(5);
        worker.step().await;
        assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    });
    read.unwrap();
    assert!(
        !harness.alert().contains("appeared again"),
        "{}",
        harness.alert()
    );
    assert_eq!(
        harness.daemon.open_lease_count().await.unwrap(),
        1,
        "settling"
    );
}

#[tokio::test]
async fn a_runtime_that_appears_for_an_ended_lease_without_a_sighting_is_deleted() {
    // The create was refused (the lease is voided), or its operation found no capacity.
    for capacity_failure in [false, true] {
        let harness = Harness::calibrated().await;
        harness.reserved_lease(3_600).await;
        let reply = |status, body: &str| Fault::Reply {
            status,
            body: body.into(),
        };
        if capacity_failure {
            harness.sim.inject_once(
                Route::CreateRuntime,
                reply(200, r#"{"name":"operations/create-x"}"#),
            );
            harness.sim.inject(
                Route::GetOperation,
                reply(
                    200,
                    r#"{"name":"operations/create-x","done":true,"error":{"code":8}}"#,
                ),
            );
        } else {
            harness.sim.inject_once(
                Route::CreateRuntime,
                reply(400, r#"{"error":{"status":"INVALID_ARGUMENT"}}"#),
            );
        }
        harness.orchestrator().step().await;
        harness.stop_worker().step().await;
        harness.clock.advance(1_200);
        harness.settle().await;
        assert_eq!(harness.daemon.open_lease_count().await.unwrap(), 0);

        let runtime = created_runtime(&harness);
        let mut worker = harness.stop_worker();
        // Two cycles. In the first one, the delete does not take effect at once.
        for (cycle, ignored) in [(1, true), (2, false)] {
            harness.clock.advance(100);
            harness.sim.add_runtime(&runtime, "VARIANT_GPU", "L4");
            observe_profile(&harness.daemon, PROFILE).await.unwrap();
            assert!(
                harness.alert().contains("appeared again"),
                "{capacity_failure} {cycle}: {}",
                harness.alert()
            );
            harness.sim.set_delete_ignored(ignored);
            worker.step().await;
            if ignored {
                harness.sim.set_delete_ignored(false);
                harness.clock.advance(100);
                worker.step().await;
            }
            assert!(harness.sim.runtime_names().is_empty(), "{cycle}");
            assert_eq!(harness.daemon.open_lease_count().await.unwrap(), 0);
        }
    }
}

#[tokio::test]
async fn a_reappeared_runtime_blocks_new_admissions_until_it_is_removed() {
    let harness = Harness::calibrated().await;
    let (_, runtime) = settling_lease(&harness).await;
    harness.clock.advance(1_200);
    harness.settle().await;
    harness.sim.add_runtime(&runtime, "VARIANT_GPU", "L4");
    observe_profile(&harness.daemon, PROFILE).await.unwrap();

    // The delete is queued, so nothing new can start.
    harness.clock.advance(1_200);
    let approval = harness.approve_runtime(600).await;
    let response = harness.send(Harness::runtime_request(&approval, 600)).await;
    let PublicIpcPayload::RuntimeRejected { decision } = response.payload else {
        panic!("{:?}", response.payload);
    };
    assert_eq!(
        decision.reasons,
        [AdmissionBlockReason::ReconciliationPending]
    );

    harness.stop_worker().step().await;
    harness.clock.advance(1_200);
    let response = harness.send(Harness::runtime_request(&approval, 600)).await;
    admitted(response);
}

#[tokio::test]
async fn the_scheduled_account_check_finds_a_reappeared_runtime_on_an_idle_account() {
    let harness = Harness::calibrated().await;
    let (_, runtime) = settling_lease(&harness).await;
    harness.clock.advance(1_200);
    harness.settle().await;
    // Nothing runs, so no lease asks for a read of the account.
    harness.sim.add_runtime(&runtime, "VARIANT_GPU", "L4");
    let lists = harness.sim.requests_for(Route::ListRuntimes).len();
    collect_account(&harness.daemon).await;
    assert!(harness.sim.requests_for(Route::ListRuntimes).len() > lists);
    assert!(
        harness.alert().contains("appeared again"),
        "{}",
        harness.alert()
    );
    harness.stop_worker().step().await;
    assert!(harness.sim.runtime_names().is_empty());
}

// ---------------------------------------------------------------------------
// Create: the last deadline check, and what counts as a refusal
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_deadline_that_passes_while_the_send_is_saved_sends_nothing() {
    let harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(600).await;
    harness.advance_after("create request sent", 600);
    harness.orchestrator().step().await;
    assert!(harness.sim.requests_for(Route::CreateRuntime).is_empty());
    assert_eq!(harness.state(&lease), None, "voided");
}

#[tokio::test]
async fn a_deadline_that_passes_while_a_retry_is_saved_stops_the_lease() {
    let harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(600).await;
    harness
        .sim
        .inject_once(Route::CreateRuntime, Fault::Disconnect);
    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    harness.clock.advance(15);
    harness.advance_after("create request sent again", 600);
    orchestrator.step().await;
    assert_eq!(harness.sim.requests_for(Route::CreateRuntime).len(), 1);
    // The first request left the Mac, so the lease is not voided.
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
}

#[tokio::test]
async fn a_429_keeps_the_reservation_and_the_removal_until_the_runtime_shows() {
    let harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(3_600).await;
    harness.sim.inject_once(
        Route::CreateRuntime,
        Fault::Refuse {
            status: 429,
            rpc_status: "RESOURCE_EXHAUSTED",
        },
    );
    harness.orchestrator().step().await;
    // Nothing shows yet: the runtime and the list can lag behind the create.
    assert_eq!(harness.state(&lease), Some(LeaseState::Starting));
    assert!(harness.snapshot().runtime_leases[0].reserved_mcu.0 > 0);

    harness.stop(&lease).await;
    let mut worker = harness.stop_worker();
    worker.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));

    let runtime = created_runtime(&harness);
    harness.sim.add_runtime(&runtime, "VARIANT_GPU", "L4");
    harness.clock.advance(100);
    worker.step().await;
    assert!(harness.sim.runtime_names().is_empty());
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
}

#[tokio::test]
async fn an_operation_reply_with_another_name_proves_no_capacity_failure() {
    let harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(3_600).await;
    let reply = |body: &str| Fault::Reply {
        status: 200,
        body: body.into(),
    };
    harness.sim.inject_once(
        Route::CreateRuntime,
        reply(r#"{"name":"operations/create-x"}"#),
    );
    harness.sim.inject(
        Route::GetOperation,
        reply(r#"{"name":"operations/create-y","done":true,"error":{"code":8}}"#),
    );
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Starting));
}

// ---------------------------------------------------------------------------
// An explicit refresh reads each credential again
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_refresh_after_a_new_sign_in_uses_the_new_credential() {
    for request in [
        PublicIpcRequest::RefreshColab,
        PublicIpcRequest::RefreshColabAccount {
            profile_id: PROFILE.into(),
        },
    ] {
        let harness = Harness::start().await;
        let other = simulator::oauth_credential_json().replace(REFRESH_TOKEN, "another-token");
        harness
            .keychain
            .insert("google-colab-cli", "oauth_token", other);
        let label = format!("{request:?}");
        harness.send(request).await;
        let issue = harness.snapshot().accounts[0]
            .monitor
            .as_ref()
            .and_then(|monitor| monitor.check.as_ref())
            .and_then(|check| check.issue);
        assert_eq!(issue, Some(ColabIssue::Rejected), "{label}");
    }
}

// ---------------------------------------------------------------------------
// One rate cap over all accounts counts the live burn of each
// ---------------------------------------------------------------------------

/// A successful check of the `lsc` account, which is another Google account than `per`.
fn record_lsc_rate(writer: &mut LedgerWriter, rate_mcu_h: i64) {
    let check = ColabCheck {
        checked_wall_s: T0,
        auth: ColabAuth::Oauth,
        account_id: Some("b".repeat(64)),
        stage: ColabStage::Usage,
        issue: None,
        reading: Some(AccountReading {
            observed_wall_s: T0,
            balance_mcu: MilliCu(500_000),
            rate_mcu_h: MilliCu(rate_mcu_h),
            active_assignments: 1,
        }),
        inventory: ColabInventory::default(),
    };
    writer
        .record_colab_check_for_profile("lsc", &check)
        .unwrap();
}

#[tokio::test]
async fn the_live_burn_of_another_account_counts_against_the_one_rate_cap() {
    // 15,023 + 2,977 mCU/h is the cap of 18,000 mCU/h.
    for (external, admits) in [(15_023, true), (15_024, false), (17_000, false)] {
        let mut harness = Harness::calibrated().await;
        harness
            .with_ledger(move |writer| record_lsc_rate(writer, external))
            .await;
        let approval = harness.approve_runtime(600).await;
        let response = harness.send(Harness::runtime_request(&approval, 600)).await;
        match response.payload {
            PublicIpcPayload::RuntimeAdmitted { .. } => assert!(admits, "{external}"),
            PublicIpcPayload::RuntimeRejected { decision } => {
                assert!(!admits, "{external}: {:?}", decision.reasons);
                assert!(
                    decision.reasons.iter().any(|reason| matches!(
                        reason,
                        AdmissionBlockReason::CombinedRateExceeded { .. }
                    )),
                    "{external}: {:?}",
                    decision.reasons
                );
            }
            other => panic!("{other:?}"),
        }
    }
}

/// The burn that a Cockpit lease of the other account explains is not counted again beside
/// the planned rate of that lease.
#[tokio::test]
async fn the_burn_of_a_lease_of_another_account_counts_one_time() {
    let mut harness = Harness::calibrated().await;
    harness
        .with_ledger(|writer| {
            record_lsc_rate(writer, 3_554);
            writer
                .raw_connection()
                .execute(
                    &format!(
                        "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane,
                            accelerator, state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu,
                            created_wall_s, job_label, profile_id, verified_subject_id,
                            hardware_key)
                         VALUES ('other', 'other', '{OWNER}', 'TPU', 'TPU v5e-1', 'ACTIVE', 3554,
                            3600, 960, 7000, {T0}, 'test', 'lsc', '{}',
                            'VARIANT_TPU/V5E1/SHAPE_STANDARD')",
                        "b".repeat(64)
                    ),
                    [],
                )
                .unwrap();
        })
        .await;
    let approval = harness.approve_runtime(600).await;
    let response = harness.send(Harness::runtime_request(&approval, 600)).await;
    let PublicIpcPayload::RuntimeAdmitted { decision, .. } = response.payload else {
        panic!("{:?}", response.payload);
    };
    assert_eq!(decision.combined_rate_mcu_h, MilliCu(3_554 + 2_977));
}

// ---------------------------------------------------------------------------
// A quarantined lease that a person closes
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_closed_quarantined_lease_with_a_subject_settles_after_the_cooldown() {
    let mut harness = Harness::calibrated().await;
    harness
        .with_ledger(|writer| {
            let subject = writer
                .list_accounts()
                .unwrap()
                .into_iter()
                .find(|a| a.profile_id == PROFILE)
                .and_then(|a| a.verified_subject_id)
                .unwrap();
            writer
                .raw_connection()
                .execute(
                    &format!(
                        "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane,
                            accelerator, state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu,
                            created_wall_s, job_label, profile_id, verified_subject_id,
                            hardware_key, quarantined)
                         VALUES ('legacy', 'legacy', '{OWNER}', 'GPU', 'L4', 'ACTIVE', 2977, 600,
                            960, 1291, {T0}, 'legacy', '{PROFILE}', '{subject}', '{L4}', 1)"
                    ),
                    [],
                )
                .unwrap();
        })
        .await;
    let response = harness
        .send(PublicIpcRequest::ConfirmAmbiguousAbsent {
            lease_id: "legacy".into(),
            note: "checked in Colab".into(),
        })
        .await;
    assert!(response.ok, "{:?}", response.payload);
    assert_eq!(harness.state("legacy"), Some(LeaseState::Settling));
    harness.clock.advance(1_200);
    assert_eq!(harness.settle().await, ["legacy"]);
}

// ---------------------------------------------------------------------------
// Initial C1: missing or empty Runtime.version vs omitted masked version
// ---------------------------------------------------------------------------

#[tokio::test]
async fn initial_c1_with_missing_or_empty_image_version_never_activates_and_stops() {
    for omit in [true, false] {
        let mut harness = Harness::start().await;
        if omit {
            harness.sim.omit_image_version(true);
        } else {
            harness.sim.set_image_version("");
        }
        let approval = harness.approve_calibration().await;
        let lease = admitted(harness.start_calibration(&approval).await);
        let mut orchestrator = harness.orchestrator();

        for probe in 1..=2 {
            orchestrator.step().await;
            assert_eq!(
                harness.state(&lease),
                Some(LeaseState::Starting),
                "omit={omit} probe={probe}"
            );
            assert!(!harness.snapshot().accounts[0].g11_passed);
        }
        orchestrator.step().await;
        assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
        assert!(!harness.snapshot().accounts[0].g11_passed);
        assert_eq!(gate_rows(&mut harness, "G4", &lease).await, []);
        assert_eq!(gate_rows(&mut harness, "G11", &lease).await, []);

        harness.stop_worker().step().await;
        assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
        assert!(harness.sim.runtime_names().is_empty());
    }
}

#[tokio::test]
async fn initial_c1_with_omitted_masked_version_but_valid_unmasked_version_activates() {
    let mut harness = Harness::start().await;
    harness.sim.omit_masked_image_version(true);
    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);

    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    assert_eq!(
        harness.lease(&lease).unwrap().image_version.as_deref(),
        Some("sim-image-1")
    );
    assert_eq!(
        gate_rows(&mut harness, "G4", &lease).await,
        [(
            "PASS".to_string(),
            "2 listening socket(s), loopback only: true".to_string()
        )]
    );
}

#[tokio::test]
async fn initial_c1_pins_runtime_version_across_retry_and_activates_with_echoed_version() {
    let mut harness = Harness::start().await;
    harness.sim.echo_requested_version(true);
    harness
        .sim
        .inject_once(Route::CreateRuntime, Fault::Disconnect);
    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);
    let mut orchestrator = harness.orchestrator();

    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Starting));
    assert_eq!(harness.sim.requests_for(Route::CreateRuntime).len(), 1);

    harness.clock.advance(10);
    orchestrator.step().await;

    let creates = harness.sim.requests_for(Route::CreateRuntime);
    assert_eq!(creates.len(), 2);
    assert_eq!(creates[0].query, creates[1].query);
    for create in &creates {
        let body: Value = serde_json::from_str(&create.body).unwrap();
        assert_eq!(
            body.get("version").and_then(Value::as_str),
            Some(DEFAULT_PINNED_RUNTIME_VERSION)
        );
    }

    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    assert_eq!(
        harness.lease(&lease).unwrap().image_version.as_deref(),
        Some(DEFAULT_PINNED_RUNTIME_VERSION)
    );
    assert_eq!(
        gate_rows(&mut harness, "G4", &lease).await,
        [(
            "PASS".to_string(),
            "2 listening socket(s), loopback only: true".to_string()
        )]
    );
    let lease_detail = format!("lease {lease}");
    let g4_images: Vec<Option<String>> = harness
        .with_ledger(move |writer| {
            let mut statement = writer
                .raw_connection()
                .prepare(
                    "SELECT image_version FROM account_gate_audit_seq
                     WHERE gate_id = 'G4' AND detail = ?1 ORDER BY seq",
                )
                .unwrap();
            statement
                .query_map([&lease_detail], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        })
        .await;
    assert_eq!(
        g4_images,
        [Some(DEFAULT_PINNED_RUNTIME_VERSION.to_string())]
    );
}

#[tokio::test]
async fn initial_c1_waits_for_proxy_warmup_without_counting_probe_failures_then_activates() {
    let mut harness = Harness::start().await;
    harness.sim.echo_requested_version(true);
    for fault in [
        Fault::Unavailable,
        Fault::Disconnect,
        Fault::Reply {
            status: 502,
            body: String::new(),
        },
        Fault::Reply {
            status: 504,
            body: String::new(),
        },
        Fault::Reply {
            status: 404,
            body: String::new(),
        },
    ] {
        harness.sim.inject_once(Route::ListKernels, fault);
    }

    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);
    let mut orchestrator = harness.orchestrator();

    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Starting));
    assert_eq!(harness.sim.requests_for(Route::ListKernels).len(), 1);
    assert!(harness.sim.requests_for(Route::CreateKernel).is_empty());

    // Calling again within PROBE_WARMUP_SPACING_S does not probe again.
    harness.clock.advance(5);
    orchestrator.step().await;
    assert_eq!(harness.sim.requests_for(Route::ListKernels).len(), 1);
    assert_eq!(harness.state(&lease), Some(LeaseState::Starting));

    for attempt in 2..=5 {
        harness.clock.advance(10);
        orchestrator.step().await;
        assert_eq!(harness.state(&lease), Some(LeaseState::Starting));
        assert_eq!(harness.sim.requests_for(Route::ListKernels).len(), attempt);
        assert!(harness.sim.requests_for(Route::CreateKernel).is_empty());
    }

    harness.clock.advance(10);
    orchestrator.step().await;
    assert_eq!(harness.sim.requests_for(Route::ListKernels).len(), 6);
    assert_eq!(harness.sim.requests_for(Route::CreateKernel).len(), 1);
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    assert_eq!(
        harness.lease(&lease).unwrap().image_version.as_deref(),
        Some(DEFAULT_PINNED_RUNTIME_VERSION)
    );
    assert_eq!(
        gate_rows(&mut harness, "G4", &lease).await,
        [(
            "PASS".to_string(),
            "2 listening socket(s), loopback only: true".to_string()
        )]
    );
}

#[tokio::test]
async fn initial_c1_stops_fail_closed_if_proxy_stays_unready_past_warmup_window() {
    let mut harness = Harness::start().await;
    harness.sim.echo_requested_version(true);
    harness
        .sim
        .inject(Route::ListKernels, Fault::Unavailable);
    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);
    let mut orchestrator = harness.orchestrator();

    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Starting));
    assert_eq!(harness.sim.requests_for(Route::ListKernels).len(), 1);

    harness.clock.advance(PROBE_WARMUP_WINDOW_S as u64);
    for failure in 1..=2 {
        orchestrator.step().await;
        assert_eq!(
            harness.state(&lease),
            Some(LeaseState::Starting),
            "failure={failure}"
        );
    }
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    assert!(harness.sim.requests_for(Route::CreateKernel).is_empty());
    assert_eq!(gate_rows(&mut harness, "G4", &lease).await, []);

    harness.stop_worker().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    assert!(harness.sim.runtime_names().is_empty());
}

#[tokio::test]
async fn g4_failure_records_sanitized_non_loopback_listeners_in_audit_summary() {
    let mut harness = Harness::start().await;
    harness.sim.echo_requested_version(true);
    harness
        .sim
        .set_kernel_script(KernelScript::Report(G4_FAIL_REPORT.into()));
    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);

    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    assert_eq!(
        gate_rows(&mut harness, "G4", &lease).await,
        [(
            "FAIL".to_string(),
            "2 listening socket(s), loopback only: false; non-loopback: tcp:0.0.0.0:22".to_string()
        )]
    );

    harness.stop_worker().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    assert!(harness.sim.runtime_names().is_empty());
}

#[tokio::test]
async fn initial_c1_passes_g4_with_observed_colab_container_sockets_and_rejects_extra_exposed_port() {
    let colab_allowed = r#"{"gpu_name":"NVIDIA L4","vram_mb":23034,"ram_mb":54229,"tcp_listeners":[{"proto":"tcp6","local_addr":"::","port":8080,"is_loopback":false},{"proto":"tcp","local_addr":"172.28.0.2","port":6000,"is_loopback":false},{"proto":"tcp","local_addr":"172.28.0.2","port":9000,"is_loopback":false},{"proto":"tcp","local_addr":"127.0.0.1","port":3453,"is_loopback":true}]}"#;
    let mut harness = Harness::start().await;
    harness.sim.echo_requested_version(true);
    harness
        .sim
        .set_kernel_script(KernelScript::Report(colab_allowed.into()));
    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);

    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    assert_eq!(
        harness.lease(&lease).unwrap().image_version.as_deref(),
        Some(DEFAULT_PINNED_RUNTIME_VERSION)
    );
    assert_eq!(
        gate_rows(&mut harness, "G4", &lease).await,
        [(
            "PASS".to_string(),
            "4 listening socket(s), loopback + allowlisted Colab sockets only: tcp6:[::]:8080,tcp:172.28.0.2:6000,tcp:172.28.0.2:9000".to_string()
        )]
    );

    let colab_plus_ssh = r#"{"gpu_name":"NVIDIA L4","vram_mb":23034,"ram_mb":54229,"tcp_listeners":[{"proto":"tcp6","local_addr":"::","port":8080,"is_loopback":false},{"proto":"tcp","local_addr":"172.28.0.2","port":6000,"is_loopback":false},{"proto":"tcp","local_addr":"172.28.0.2","port":9000,"is_loopback":false},{"proto":"tcp","local_addr":"127.0.0.1","port":3453,"is_loopback":true},{"proto":"tcp","local_addr":"0.0.0.0","port":22,"is_loopback":false}]}"#;
    let mut harness = Harness::start().await;
    harness.sim.echo_requested_version(true);
    harness
        .sim
        .set_kernel_script(KernelScript::Report(colab_plus_ssh.into()));
    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);

    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    assert_eq!(
        gate_rows(&mut harness, "G4", &lease).await,
        [(
            "FAIL".to_string(),
            "5 listening socket(s), loopback only: false; non-loopback: tcp:0.0.0.0:22"
                .to_string()
        )]
    );

    harness.stop_worker().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    assert!(harness.sim.runtime_names().is_empty());
}
