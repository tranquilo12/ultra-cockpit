//! Regressions for the final Phase C backend findings. Everything runs offline against the
//! loopback simulator, an in-memory Keychain and a manual clock.

mod common;

use std::time::{Duration, Instant};

use common::{Harness, L4, OWNER, PROFILE, T0, admitted};
use ultra_contract::{
    CalibrationApprovalRequest, ProviderOperationState, PublicIpcPayload, PublicIpcRequest,
    PublicIpcResponse, RuntimeApprovalRequest, RuntimeLeaseRequest,
};
use ultra_control::orchestrator::observe_profile;
use ultra_domain::{
    Accelerator, HardwareCatalogEntry, HardwareSpecKey, LeaseState, MilliCu, Seconds, SleepPolicy,
    WorkloadProfile,
};
use ultra_provider::canonical_c1_diagnostic_sha256;
use ultra_provider::simulator::{self, Fault, Route};
use ultra_store::{
    LedgerKind, LedgerWriter, OpenMode, ProviderOpKind, ProviderOpState, ProviderOperationRecord,
    RuntimeLeaseRecord,
};

const LSC: &str = "lsc";
const PER_SUBJECT: &str = "sim-subject-alpha";
const OTHER_SUBJECT: &str = "sim-subject-beta";

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// A second connection to the ledger of a running daemon.
fn ledger(harness: &Harness) -> LedgerWriter {
    LedgerWriter::open_file_with_kind(
        &harness.db,
        OpenMode::ExistingOnly,
        LedgerKind::Simulation,
        harness.now(),
    )
    .unwrap()
}

fn record(harness: &Harness, lease: &str) -> RuntimeLeaseRecord {
    ledger(harness).runtime_lease(lease).unwrap()
}

fn text(harness: &Harness, sql: &str) -> Vec<String> {
    let writer = ledger(harness);
    let mut statement = writer.raw_connection().prepare(sql).unwrap();
    statement
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn g11_rows(harness: &Harness, lease: &str) -> Vec<String> {
    text(
        harness,
        &format!(
            "SELECT status || ' ' || evidence_summary FROM account_gate_audit_seq
             WHERE gate_id = 'G11' AND detail = 'lease {lease}' ORDER BY seq"
        ),
    )
}

fn reasons(response: &PublicIpcResponse) -> String {
    match &response.payload {
        PublicIpcPayload::RuntimeRejected { decision } => {
            serde_json::to_value(&decision.reasons).unwrap().to_string()
        }
        PublicIpcPayload::RuntimeAdmitted { .. } => String::new(),
        other => panic!("no decision: {other:?}"),
    }
}

/// Give the second profile its own Keychain item and sign it in as `subject`.
async fn enroll_lsc(harness: &mut Harness, subject: &str) {
    harness.keychain.insert(
        "ultra-cockpit.colab",
        LSC,
        simulator::oauth_credential_json(),
    );
    let now = harness.now();
    harness
        .with_ledger(move |writer| {
            let mut account = writer
                .list_accounts()
                .unwrap()
                .into_iter()
                .find(|a| a.profile_id == LSC)
                .unwrap();
            account.gcp_project_id = Some(simulator::QUOTA_PROJECT.into());
            writer.upsert_account(&account, now).unwrap();
        })
        .await;
    // The daemon restarted, so each profile signs in again. The simulator gives a token the
    // subject that is current when it issues it.
    harness.sim.set_subject(PER_SUBJECT);
    observe_profile(&harness.daemon, PROFILE).await.unwrap();
    harness.sim.set_subject(subject);
    observe_profile(&harness.daemon, LSC).await.unwrap();
    harness.sim.set_subject(PER_SUBJECT);
}

fn set_l4_rate(writer: &mut LedgerWriter, rate_mcu_h: i64) {
    writer
        .upsert_hardware_catalog(
            &HardwareCatalogEntry::new(
                HardwareSpecKey::from_accelerator(Accelerator::L4Ada),
                true,
                Some((MilliCu(rate_mcu_h), T0)),
                Some(23_034),
            ),
            T0,
        )
        .unwrap();
}

async fn request_l4(harness: &Harness) -> PublicIpcResponse {
    let approval = harness.approve_runtime(600).await;
    harness.send(Harness::runtime_request(&approval, 600)).await
}

/// Run one orchestrator step and drop it as soon as its stop is published, as a shutdown does.
async fn interrupt_after_stop(harness: &Harness) {
    let mut snapshots = harness.daemon.subscribe_snapshots();
    let mut orchestrator = harness.orchestrator();
    let stopped = async {
        while !snapshots
            .borrow_and_update()
            .recent_events
            .iter()
            .any(|event| event.summary.starts_with("Stop recorded"))
        {
            snapshots.changed().await.unwrap();
        }
    };
    tokio::select! {
        biased;
        () = stopped => {}
        () = orchestrator.step() => {}
    }
}

/// An admitted L4 lease that keeps running over a sleep.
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

/// A released, not yet settled L4 lease and the ID of its removed runtime.
async fn settling_lease(harness: &Harness) -> (String, String) {
    let lease = harness.active_lease(3_600).await;
    let runtime = harness.lease(&lease).unwrap().runtime_id.unwrap();
    harness.stop(&lease).await;
    harness.stop_worker().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    (lease, runtime)
}

/// A TPU lease of the same account that no create request names yet.
fn seed_unsent_tpu_lease(writer: &mut LedgerWriter) {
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
}

/// [`seed_unsent_tpu_lease`], sighted and active with `runtime`.
fn seed_active_tpu_lease(writer: &mut LedgerWriter, runtime: &str) {
    seed_unsent_tpu_lease(writer);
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
            &ultra_store::ObservedRuntime {
                runtime_id: runtime.into(),
                hardware_key: "VARIANT_TPU/V5E1/SHAPE_STANDARD".into(),
                image_version: Some("sim-image-1".into()),
                wall_s: T0,
                read_removal_seq: 0,
            },
        )
        .unwrap();
    writer
        .mark_runtime_active("tpu", Some("sim-image-1"), T0)
        .unwrap();
}

const TPU_RUNTIME: &str = "uc-fedcba9876543210fedcba9876543210";

// ---------------------------------------------------------------------------
// B1: the stop and its G11 failure commit together
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_interruption_right_after_the_stop_keeps_the_g11_failure() {
    let mut harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    // 600 mCU in 700 s is above the plan of 2,977 mCU/h. The live rate alone is not.
    harness.clock.advance(700);
    harness.sim.set_usage(741.9, 2.0, 1);
    interrupt_after_stop(&harness).await;
    harness.restart(None).await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));

    // A removal that is confirmed two hours later would spread the same change over so long
    // that it looks far below the plan.
    harness.clock.sleep(7_200);
    harness.stop_worker().step().await;
    harness.clock.advance(1_200);
    harness.sim.set_usage(741.9, 0.0, 0);
    assert_eq!(harness.settle().await, std::slice::from_ref(&lease));

    assert!(!harness.snapshot().accounts[0].g11_passed);
    assert_eq!(
        g11_rows(&harness, &lease),
        ["FAIL burned 3086 mCU/h, above the planned 2977 mCU/h"]
    );
}

#[tokio::test]
async fn a_calibration_above_the_cap_records_its_failure_with_the_stop() {
    let harness = Harness::start().await;
    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    harness.clock.advance(30);
    harness.sim.set_usage(742.4, 18.001, 1);
    interrupt_after_stop(&harness).await;

    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    assert_eq!(
        g11_rows(&harness, &lease),
        ["FAIL burned 18001 mCU/h, above the planned 18000 mCU/h"]
    );
}

// ---------------------------------------------------------------------------
// M1: only a lease with a runtime widens the live limit
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_unsent_lease_on_the_other_lane_does_not_widen_the_live_limit() {
    let mut harness = Harness::calibrated().await;
    let gpu = harness.active_lease(3_600).await;
    harness.with_ledger(seed_unsent_tpu_lease).await;
    harness.clock.advance(60);
    // Above the GPU plan of 2,977, below the sum with the TPU plan of 3,554.
    harness.sim.set_usage(742.4, 5.0, 1);
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&gpu), Some(LeaseState::StopRequested));
    assert_eq!(
        g11_rows(&harness, &gpu),
        ["FAIL burned 5000 mCU/h, above the planned 2977 mCU/h"]
    );
}

#[tokio::test]
async fn two_active_runtimes_above_their_sum_both_stop_in_one_step() {
    for (rate, stopped) in [(6.531, false), (6.532, true)] {
        let mut harness = Harness::calibrated().await;
        let gpu = harness.active_lease(3_600).await;
        harness
            .with_ledger(|writer| seed_active_tpu_lease(writer, TPU_RUNTIME))
            .await;
        harness.sim.add_runtime(TPU_RUNTIME, "VARIANT_TPU", "V5E1");
        assert_eq!(harness.state("tpu"), Some(LeaseState::Active));
        harness.clock.advance(60);
        harness.sim.set_usage(742.4, rate, 2);
        harness.orchestrator().step().await;
        let expected = if stopped {
            LeaseState::StopRequested
        } else {
            LeaseState::Active
        };
        assert_eq!(harness.state(&gpu), Some(expected), "{rate}");
        assert_eq!(harness.state("tpu"), Some(expected), "{rate}");
        // The rate of two runtimes belongs to neither lease alone.
        assert_eq!(g11_rows(&harness, &gpu), Vec::<String>::new());
    }
}

#[tokio::test]
async fn one_listed_runtime_is_judged_against_the_plan_of_its_own_lane_only() {
    let mut harness = Harness::calibrated().await;
    let gpu = harness.active_lease(3_600).await;
    // The TPU lane is active, but the provider lists only the GPU runtime.
    harness
        .with_ledger(|writer| seed_active_tpu_lease(writer, TPU_RUNTIME))
        .await;
    harness.clock.advance(60);
    // Above both plans. It is the burn of the GPU runtime, and proves nothing about the TPU.
    harness.sim.set_usage(742.4, 5.0, 1);
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&gpu), Some(LeaseState::StopRequested));
    assert_eq!(harness.state("tpu"), Some(LeaseState::Active));
    assert_eq!(g11_rows(&harness, "tpu"), Vec::<String>::new());
}

// ---------------------------------------------------------------------------
// B2 and C8: one live rate over all profiles
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_second_profile_of_one_google_account_cannot_lower_the_rate_at_the_cap() {
    // Both profiles read in the same second. 17,000 + 1,000 is at the cap, 1 more is above it.
    for (lsc_cu_h, per_cu_h) in [(17.0, 1.0), (1.0, 17.0)] {
        for (l4_rate, refused) in [(1_000, false), (1_001, true)] {
            let mut harness = Harness::calibrated().await;
            enroll_lsc(&mut harness, PER_SUBJECT).await;
            harness
                .with_ledger(|writer| set_l4_rate(writer, l4_rate))
                .await;
            harness.sim.set_usage(742.5, lsc_cu_h, 0);
            observe_profile(&harness.daemon, LSC).await.unwrap();
            harness.sim.set_usage(742.5, per_cu_h, 0);
            let response = request_l4(&harness).await;
            assert_eq!(
                reasons(&response).contains("CombinedRateExceeded"),
                refused,
                "lsc {lsc_cu_h}, per {per_cu_h}, L4 {l4_rate}: {}",
                reasons(&response)
            );
        }
    }
}

#[tokio::test]
async fn one_failed_check_does_not_erase_the_burn_of_another_account() {
    let mut harness = Harness::calibrated().await;
    enroll_lsc(&mut harness, OTHER_SUBJECT).await;
    harness.sim.set_usage(742.5, 17.0, 0);
    observe_profile(&harness.daemon, LSC).await.unwrap();
    harness.clock.advance(600);
    harness.sim.inject_once(Route::CcuInfo, Fault::Unavailable);
    observe_profile(&harness.daemon, LSC).await.unwrap_err();

    harness.sim.set_usage(742.5, 1.0, 0);
    let response = request_l4(&harness).await;
    assert!(
        reasons(&response).contains("CombinedRateExceeded"),
        "{}",
        reasons(&response)
    );
    // After 900 s the old reading says nothing more.
    harness.clock.advance(301);
    let response = request_l4(&harness).await;
    assert!(
        !reasons(&response).contains("CombinedRateExceeded"),
        "{}",
        reasons(&response)
    );
}

// ---------------------------------------------------------------------------
// M2 and M5: the removal sequence
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_runtime_reappears_twice_in_one_second_and_after_the_clock_steps_back() {
    let harness = Harness::calibrated().await;
    let (lease, runtime) = settling_lease(&harness).await;
    for cycle in 1..=3 {
        if cycle == 3 {
            harness.clock.set_back(3_600);
        }
        harness.sim.add_runtime(&runtime, "VARIANT_GPU", "L4");
        observe_profile(&harness.daemon, PROFILE).await.unwrap();
        harness.stop_worker().step().await;
        assert!(
            harness.sim.runtime_names().is_empty(),
            "cycle {cycle}: the runtime was not deleted"
        );
        assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    }
}

#[tokio::test]
async fn a_wake_reply_that_arrives_after_the_release_changes_nothing() {
    let harness = Harness::calibrated().await;
    // A lease that stops on sleep is only stopped at a wake. One that keeps running records
    // what the wake read showed.
    let lease = keep_running_lease(&harness).await;
    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    let runtime = harness.lease(&lease).unwrap().runtime_id.unwrap();
    harness.clock.sleep(300);
    harness.reaper().step(&harness.daemon).await.unwrap();
    assert_eq!(harness.state(&lease), Some(LeaseState::Unknown));

    // The wake read is held back while the lease stops and its removal is confirmed. Its reply
    // still names the runtime.
    harness.sim.inject_once(
        Route::GetRuntime,
        Fault::Delay(Duration::from_millis(1_500)),
    );
    let mut worker = harness.stop_worker();
    tokio::join!(orchestrator.step(), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        harness.stop(&lease).await;
        worker.step().await;
        assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
        harness.sim.add_runtime(&runtime, "VARIANT_GPU", "L4");
    });

    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    assert_eq!(
        text(&harness, "SELECT state FROM runtimes"),
        ["REMOVAL_CONFIRMED"]
    );
    assert!(ledger(&harness).pending_stop_effects().unwrap().is_empty());

    // The runtime that the simulator still lists is a new appearance. It is deleted, and the
    // lease then settles.
    observe_profile(&harness.daemon, PROFILE).await.unwrap();
    harness.stop_worker().step().await;
    harness.clock.advance(1_200);
    assert_eq!(harness.settle().await, std::slice::from_ref(&lease));
}

// ---------------------------------------------------------------------------
// M3 and C4: one read of a profile at a time, stored as one event
// ---------------------------------------------------------------------------

#[tokio::test]
async fn two_reads_of_one_profile_run_one_after_the_other() {
    let harness = Harness::start().await;
    harness
        .sim
        .inject_once(Route::CcuInfo, Fault::Delay(Duration::from_millis(800)));
    let before = harness.sim.requests_for(Route::CcuInfo).len();
    let (first, second, while_first_waits) = tokio::join!(
        observe_profile(&harness.daemon, PROFILE),
        async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            observe_profile(&harness.daemon, PROFILE).await
        },
        async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            harness.sim.requests_for(Route::CcuInfo).len()
        },
    );
    first.unwrap();
    second.unwrap();
    assert_eq!(
        while_first_waits,
        before + 1,
        "the second read did not wait"
    );
    assert_eq!(harness.sim.requests_for(Route::CcuInfo).len(), before + 2);
}

#[tokio::test]
async fn a_balance_with_a_reappeared_runtime_does_not_settle_the_lease() {
    let harness = Harness::calibrated().await;
    let (lease, runtime) = settling_lease(&harness).await;
    harness.clock.advance(1_200);
    harness.sim.add_runtime(&runtime, "VARIANT_GPU", "L4");
    // One response holds the balance from after the cooldown and the runtime.
    observe_profile(&harness.daemon, PROFILE).await.unwrap();
    assert_eq!(harness.settle().await, Vec::<String>::new());
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
}

// ---------------------------------------------------------------------------
// M6: hardware eligibility of each account
// ---------------------------------------------------------------------------

/// A complete specification list without L4.
const SPECS_WITHOUT_L4: &str = r#"{"runtimeSpecs":[
    {"key":{"variant":"VARIANT_GPU","accelerator":"A100","shape":"SHAPE_HIGHMEM"},"eligible":true}
]}"#;

fn omit_l4_once(harness: &Harness) {
    harness.sim.inject_once(
        Route::RuntimeSpecs,
        Fault::Reply {
            status: 200,
            body: SPECS_WITHOUT_L4.into(),
        },
    );
}

async fn start_c1(harness: &Harness, profile: &str) -> PublicIpcResponse {
    let approval = harness
        .send(PublicIpcRequest::ApproveCalibration(
            CalibrationApprovalRequest {
                profile_id: profile.into(),
                owner_id: OWNER.into(),
                hardware_key: L4.into(),
                diagnostic_sha256: canonical_c1_diagnostic_sha256(),
                max_ttl_s: Seconds(1_200),
                max_reservation_mcu: MilliCu(33_000),
                expires_wall_s: harness.now() + 3_600,
            },
        ))
        .await;
    let PublicIpcPayload::ApprovalIssued(view) = approval.payload else {
        panic!("no approval: {approval:?}");
    };
    harness
        .send(PublicIpcRequest::StartCalibration {
            approval_id: view.approval_id,
            profile_id: profile.into(),
            ttl_s: Seconds(1_200),
            diagnostic_sha256: canonical_c1_diagnostic_sha256(),
        })
        .await
}

#[tokio::test]
async fn an_account_without_a_device_does_not_take_it_from_another_account() {
    for a_reads_last in [false, true] {
        let mut harness = Harness::start().await;
        enroll_lsc(&mut harness, OTHER_SUBJECT).await;
        let a = async |harness: &Harness| {
            omit_l4_once(harness);
            observe_profile(&harness.daemon, PROFILE).await.unwrap();
        };
        let b = async |harness: &Harness| {
            observe_profile(&harness.daemon, LSC).await.unwrap();
        };
        if a_reads_last {
            b(&harness).await;
            a(&harness).await;
        } else {
            a(&harness).await;
            b(&harness).await;
        }
        // The shared row stays eligible, because one account can start the device.
        let l4 = harness
            .snapshot()
            .hardware_catalog
            .into_iter()
            .find(|item| item.hardware_key == L4)
            .unwrap();
        assert!(l4.eligible, "A reads last: {a_reads_last}");

        // Admission reads the account first, so account A omits L4 again.
        omit_l4_once(&harness);
        let response = start_c1(&harness, PROFILE).await;
        assert!(
            matches!(response.payload, PublicIpcPayload::RuntimeRejected { .. }),
            "A reads last: {a_reads_last}: {:?}",
            response.payload
        );
        admitted(start_c1(&harness, LSC).await);
    }
}

// ---------------------------------------------------------------------------
// C5: a create that the provider still works on
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_pending_create_operation_stays_accepted_after_the_quiet_period() {
    let harness = Harness::calibrated().await;
    harness.sim.set_create_immediately(false);
    // The provider shows no runtime while its operation is pending.
    harness.sim.inject(
        Route::GetRuntime,
        Fault::Refuse {
            status: 404,
            rpc_status: "NOT_FOUND",
        },
    );
    harness.sim.inject(
        Route::ListRuntimes,
        Fault::Reply {
            status: 200,
            body: "{}".into(),
        },
    );
    let lease = harness.reserved_lease(3_600).await;
    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    let create = record(&harness, &lease).create.unwrap();
    assert_eq!(create.state, ProviderOperationState::Accepted);

    harness.clock.advance(400);
    orchestrator.step().await;
    let still = record(&harness, &lease).create.unwrap();
    assert_eq!(still.state, ProviderOperationState::Accepted);

    harness.sim.clear_faults();
    harness
        .sim
        .finish_operation(&create.operation_name.unwrap(), None);
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
}

// ---------------------------------------------------------------------------
// M4: an image change and a sleep
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_sleep_after_an_image_change_still_stops_a_lease_that_stops_on_sleep() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    harness.sim.set_image_version("sim-image-2");
    let response = harness
        .send(PublicIpcRequest::ConnectRuntime {
            lease_id: lease.clone(),
        })
        .await;
    assert!(!response.ok);
    assert_eq!(harness.state(&lease), Some(LeaseState::Unknown));
    assert!(record(&harness, &lease).image_changed);

    harness.clock.sleep(300);
    harness.reaper().step(&harness.daemon).await.unwrap();
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
}

// ---------------------------------------------------------------------------
// C2: shutdown does not wait for a request that only reads
// ---------------------------------------------------------------------------

#[tokio::test]
async fn shutdown_ends_a_sync_wait_and_lets_a_refresh_finish() {
    let harness = Harness::start().await;
    harness.sim.set_usage(700.0, 0.0, 0);
    harness
        .sim
        .inject_once(Route::CcuInfo, Fault::Delay(Duration::from_millis(800)));
    let (wait, refresh, ()) = tokio::join!(
        async {
            let started = Instant::now();
            // No telemetry loop runs, so only the shutdown can end this wait early.
            let response = harness.send(PublicIpcRequest::SyncTelemetryWait).await;
            (response, started.elapsed())
        },
        harness.send(PublicIpcRequest::RefreshColab),
        async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            harness.daemon.close_admissions();
        },
    );
    let (wait, waited) = wait;
    let PublicIpcPayload::Error { message, .. } = wait.payload else {
        panic!("the wait did not end with an error: {:?}", wait.payload);
    };
    assert!(message.contains("shutting_down"), "{message}");
    assert!(waited < Duration::from_secs(5), "waited {waited:?}");

    assert!(refresh.ok, "{:?}", refresh.payload);
    assert_eq!(
        text(
            &harness,
            "SELECT CAST(json_extract(payload, '$.reading.balance_mcu') AS TEXT)
             FROM colab_checks WHERE profile_id = 'per' ORDER BY seq DESC LIMIT 1",
        ),
        ["700000"]
    );
}
