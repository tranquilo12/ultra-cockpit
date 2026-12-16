//! Regressions for the Phase C round 4 findings. Everything runs offline against the loopback
//! simulator, an in-memory Keychain and a manual clock.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{
    Harness, PROFILE, TPU_RUNTIME, admitted, keep_running_lease, ledger, record,
    seed_active_tpu_lease, seed_l4_evidence, seed_unsent_tpu_lease, text,
};
use ultra_contract::{
    ProviderOperationState, PublicIpcPayload, PublicIpcRequest, PublicIpcResponse,
};
use ultra_control::orchestrator::observe_profile;
use ultra_domain::LeaseState;
use ultra_provider::simulator::{Fault, Route};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn g11_rows(harness: &Harness, lease: &str) -> Vec<String> {
    text(
        harness,
        &format!(
            "SELECT status || ' ' || evidence_summary FROM account_gate_audit_seq
             WHERE gate_id = 'G11' AND detail = 'lease {lease}' ORDER BY seq"
        ),
    )
}

fn g4_passes(harness: &Harness, lease: &str) -> usize {
    text(
        harness,
        &format!(
            "SELECT status FROM account_gate_audit_seq
             WHERE gate_id = 'G4' AND detail = 'lease {lease}' AND status = 'PASS'"
        ),
    )
    .len()
}

fn creates(harness: &Harness) -> usize {
    harness.sim.requests_for(Route::CreateRuntime).len()
}

fn runtime_of(harness: &Harness, lease: &str) -> String {
    harness.lease(lease).unwrap().runtime_id.unwrap()
}

/// Run a step that judges the stored readings: its own account read fails, so it adds none.
async fn judge_stored_readings(harness: &Harness) {
    harness.sim.inject(Route::CcuInfo, Fault::Unavailable);
    harness.orchestrator().step().await;
    harness.sim.clear_faults();
}

async fn request_runtime(harness: &Harness) -> PublicIpcResponse {
    let approval = harness.approve_runtime(600).await;
    harness.send(Harness::runtime_request(&approval, 600)).await
}

fn is_refused(response: &PublicIpcResponse) -> bool {
    matches!(response.payload, PublicIpcPayload::RuntimeRejected { .. })
}

// ---------------------------------------------------------------------------
// B1: a G11 failure that the ledger refuses
// ---------------------------------------------------------------------------

/// The atomic stop is rolled back as a whole. An ordinary stop takes its place, with a
/// reconciliation hold that a restart keeps.
async fn assert_unsaved_failure(harness: &mut Harness, lease: &str) {
    for restarted in [false, true] {
        if restarted {
            harness.restart(None).await;
        }
        let at = format!("restarted: {restarted}");
        assert_eq!(
            harness.state(lease),
            Some(LeaseState::StopRequested),
            "{at}"
        );
        assert_eq!(g11_rows(harness, lease), Vec::<String>::new(), "{at}");
        assert_eq!(
            text(
                harness,
                "SELECT CAST(reconciliation_pending AS TEXT) FROM ledger_state"
            ),
            ["1"],
            "{at}"
        );
        assert_eq!(
            text(
                harness,
                &format!(
                    "SELECT CAST(reconciliation_pending AS TEXT) FROM account_ledger_state
                     WHERE profile_id = '{PROFILE}'"
                )
            ),
            ["1"],
            "{at}"
        );
        // The receipt of the atomic stop went with its transaction.
        assert_eq!(
            text(
                harness,
                "SELECT idempotency_key FROM idempotency_keys
                 WHERE idempotency_key LIKE 'stop:%' ORDER BY 1"
            ),
            [format!("stop:runaway-unsaved:{lease}")],
            "{at}"
        );
        // One stop was recorded, and one event says why the failure is missing.
        assert_eq!(
            text(
                harness,
                "SELECT severity FROM audit_events WHERE summary LIKE 'Stop recorded%'"
            ),
            ["CRITICAL"],
            "{at}"
        );
        assert_eq!(
            text(
                harness,
                "SELECT severity FROM audit_events
                 WHERE summary LIKE 'Gate G11 failure not saved%'"
            ),
            ["CRITICAL"],
            "{at}"
        );
        assert!(harness.snapshot().reconciliation_pending, "{at}");
    }
}

const REFUSE_G11_FAILURE: &str = "BEFORE INSERT ON account_gate_audit_seq
    WHEN NEW.gate_id = 'G11' AND NEW.status = 'FAIL'";

#[tokio::test]
async fn a_refused_g11_failure_of_a_production_runtime_holds_reconciliation() {
    let mut harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    harness.refuse_writes("refuse_g11", REFUSE_G11_FAILURE);
    harness.clock.advance(20);
    harness.sim.set_usage(742.4, 3.0, 1);
    harness.orchestrator().step().await;
    assert_unsaved_failure(&mut harness, &lease).await;
}

#[tokio::test]
async fn a_refused_g11_failure_of_a_calibration_holds_reconciliation() {
    let mut harness = Harness::start().await;
    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    harness.refuse_writes("refuse_g11", REFUSE_G11_FAILURE);
    harness.clock.advance(30);
    harness.sim.set_usage(742.4, 18.001, 1);
    harness.orchestrator().step().await;
    assert_unsaved_failure(&mut harness, &lease).await;
}

// ---------------------------------------------------------------------------
// M1: a live rate belongs to a runtime only if the same reading lists it
// ---------------------------------------------------------------------------

/// The plan of the L4 lease is 2,977 mCU/h and the plan of the TPU lease is 3,554 mCU/h.
async fn two_active_lanes() -> (Harness, String) {
    let mut harness = Harness::calibrated().await;
    let gpu = harness.active_lease(3_600).await;
    harness
        .with_ledger(|writer| seed_active_tpu_lease(writer, TPU_RUNTIME))
        .await;
    assert_eq!(harness.state("tpu"), Some(LeaseState::Active));
    (harness, gpu)
}

#[tokio::test]
async fn a_failed_runtime_list_judges_two_active_lanes_only_together() {
    let (harness, gpu) = two_active_lanes().await;
    harness.clock.advance(60);
    // Above each plan and below their sum.
    harness.record_reading(742_400, 5_000, None);
    judge_stored_readings(&harness).await;
    for lease in [gpu.as_str(), "tpu"] {
        assert_eq!(harness.state(lease), Some(LeaseState::Active), "{lease}");
        assert_eq!(g11_rows(&harness, lease), Vec::<String>::new(), "{lease}");
    }
}

#[tokio::test]
async fn a_rate_of_a_tpu_reading_does_not_move_to_the_gpu_reading_after_it() {
    let (harness, gpu) = two_active_lanes().await;
    let runtime = runtime_of(&harness, &gpu);
    harness.clock.advance(20);
    harness.record_reading(742_450, 3_500, Some(&[TPU_RUNTIME]));
    harness.clock.advance(20);
    harness.record_reading(742_400, 2_000, Some(&[&runtime]));
    judge_stored_readings(&harness).await;
    assert_eq!(harness.state(&gpu), Some(LeaseState::Active));
    assert_eq!(g11_rows(&harness, &gpu), Vec::<String>::new());
}

#[tokio::test]
async fn another_runtime_in_the_list_gives_the_lease_neither_its_rate_nor_its_use() {
    let other = "uc-0000000000000000000000000000beef";
    // First a live rate above the plan, then a balance change of 600 mCU over 700 s.
    for (advance_s, balance, rate) in [(20, 742_400, 5_000), (700, 741_900, 1_000)] {
        let harness = Harness::calibrated().await;
        let lease = harness.active_lease(3_600).await;
        let runtime = runtime_of(&harness, &lease);
        harness.clock.advance(advance_s);
        harness.record_reading(balance, rate, Some(&[other]));
        judge_stored_readings(&harness).await;
        assert_eq!(harness.state(&lease), Some(LeaseState::Active), "{rate}");
        assert_eq!(g11_rows(&harness, &lease), Vec::<String>::new(), "{rate}");

        // The same rate in a reading of its own runtime still stops the lease.
        harness.clock.advance(20);
        harness.record_reading(balance, 5_000, Some(&[&runtime]));
        judge_stored_readings(&harness).await;
        assert_eq!(
            harness.state(&lease),
            Some(LeaseState::StopRequested),
            "{rate}"
        );
    }
}

#[tokio::test]
async fn only_the_exact_runtime_id_of_the_lease_owns_a_reading() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    let runtime = runtime_of(&harness, &lease);
    harness.clock.advance(20);
    harness.record_reading(742_450, 1_000, Some(&[&runtime]));
    // The ID that the list shows changes: a longer one and a shorter one.
    for changed in [
        format!("{runtime}0"),
        runtime[..runtime.len() - 1].to_string(),
    ] {
        harness.clock.advance(20);
        harness.record_reading(742_400, 5_000, Some(&[&changed]));
        judge_stored_readings(&harness).await;
        assert_eq!(harness.state(&lease), Some(LeaseState::Active), "{changed}");
        assert_eq!(g11_rows(&harness, &lease), Vec::<String>::new());
    }
    harness.clock.advance(20);
    harness.record_reading(742_350, 5_000, Some(&[&runtime]));
    judge_stored_readings(&harness).await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    assert_eq!(
        g11_rows(&harness, &lease),
        ["FAIL burned 5000 mCU/h, above the planned 2977 mCU/h"]
    );
}

#[tokio::test]
async fn a_calibration_without_a_listed_reading_proves_no_rate() {
    let harness = Harness::start().await;
    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    let runtime = runtime_of(&harness, &lease);
    harness.clock.advance(700);
    // 500 mCU in 700 s, and no reading since the runtime started lists it.
    harness.record_reading(742_000, 2_000, None);
    judge_stored_readings(&harness).await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    assert_eq!(g11_rows(&harness, &lease), Vec::<String>::new());

    harness.clock.advance(20);
    harness.record_reading(741_900, 2_000, Some(&[&runtime]));
    judge_stored_readings(&harness).await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    assert_eq!(g11_rows(&harness, &lease).len(), 1);
}

#[tokio::test]
async fn an_unlisted_rate_above_plan_stops_a_production_lease_without_blaming_g11() {
    for listed in [None, Some(&[][..])] {
        for with_settling in [false, true] {
            let mut harness = Harness::calibrated().await;
            let lease = harness.active_lease(3_600).await;
            if with_settling {
                harness
                    .with_ledger(|writer| {
                        seed_active_tpu_lease(writer, TPU_RUNTIME);
                        writer
                            .raw_connection()
                            .execute_batch(
                                "UPDATE leases
                                 SET state = 'RELEASE_CONFIRMED',
                                     release_confirmed_wall_s = created_wall_s + 1
                                 WHERE lease_id = 'tpu';
                                 UPDATE leases SET state = 'SETTLING' WHERE lease_id = 'tpu';",
                            )
                            .unwrap();
                    })
                    .await;
            }
            harness.clock.advance(20);
            harness.record_reading(742_400, 9_000, listed);
            judge_stored_readings(&harness).await;
            assert_eq!(
                harness.state(&lease),
                Some(LeaseState::StopRequested),
                "listed: {listed:?}, with_settling: {with_settling}"
            );
            assert_eq!(
                g11_rows(&harness, &lease),
                Vec::<String>::new(),
                "listed: {listed:?}, with_settling: {with_settling}"
            );
        }
    }
}

#[tokio::test]
async fn an_unlisted_rate_above_cap_stops_a_calibration_without_blaming_g11() {
    for listed in [None, Some(&[][..])] {
        let harness = Harness::start().await;
        let approval = harness.approve_calibration().await;
        let lease = admitted(harness.start_calibration(&approval).await);
        harness.orchestrator().step().await;
        assert_eq!(harness.state(&lease), Some(LeaseState::Active));

        harness.clock.advance(20);
        harness.record_reading(742_400, 18_001, listed);
        judge_stored_readings(&harness).await;
        assert_eq!(
            harness.state(&lease),
            Some(LeaseState::StopRequested),
            "listed: {listed:?}"
        );
        assert_eq!(
            g11_rows(&harness, &lease),
            Vec::<String>::new(),
            "listed: {listed:?}"
        );
    }
}

#[tokio::test]
async fn an_unrelated_runtime_above_cap_stops_a_calibration_without_blaming_g11() {
    let harness = Harness::start().await;
    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));

    harness.clock.advance(20);
    harness.record_reading(
        742_400,
        18_001,
        Some(&["uc-0000000000000000000000000000beef"]),
    );
    judge_stored_readings(&harness).await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    assert_eq!(g11_rows(&harness, &lease), Vec::<String>::new());
}

#[tokio::test]
async fn a_balance_drop_without_a_listed_runtime_stops_without_blaming_g11() {
    for (assignments, listed) in [(0, None), (1, None), (1, Some(&[][..]))] {
        let harness = Harness::calibrated().await;
        let lease = harness.active_lease(3_600).await;
        harness.clock.advance(700);
        harness.record_reading_with_assignments(741_900, 1_000, assignments, listed);
        judge_stored_readings(&harness).await;
        assert_eq!(
            harness.state(&lease),
            Some(LeaseState::StopRequested),
            "assignments: {assignments}, listed: {listed:?}"
        );
        assert_eq!(
            g11_rows(&harness, &lease),
            Vec::<String>::new(),
            "assignments: {assignments}, listed: {listed:?}"
        );

        harness.stop_worker().step().await;
        harness.clock.advance(1_200);
        harness.sim.set_usage(741.9, 0.0, 0);
        assert_eq!(harness.settle().await, std::slice::from_ref(&lease));
        assert_eq!(
            g11_rows(&harness, &lease),
            Vec::<String>::new(),
            "assignments: {assignments}, listed: {listed:?}"
        );
    }
}

#[tokio::test]
async fn a_healthy_run_followed_by_unlisted_use_before_settlement_does_not_blame_g11() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    let runtime = runtime_of(&harness, &lease);
    harness.clock.advance(700);
    harness.record_reading(742_300, 1_500, Some(&[&runtime]));
    harness.stop(&lease).await;
    harness.stop_worker().step().await;

    harness.clock.advance(600);
    harness.record_reading_with_assignments(740_000, 12_000, 1, None);
    harness.clock.advance(600);
    harness.sim.set_usage(740.0, 0.0, 0);
    assert_eq!(harness.settle().await, std::slice::from_ref(&lease));
    assert!(
        !g11_rows(&harness, &lease)
            .iter()
            .any(|row| row.starts_with("FAIL")),
        "rows: {:?}",
        g11_rows(&harness, &lease)
    );
}

#[tokio::test]
async fn an_unsighted_lease_on_the_other_lane_does_not_widen_the_live_limit_when_unlisted() {
    let mut harness = Harness::calibrated().await;
    let gpu = harness.active_lease(3_600).await;
    harness.with_ledger(seed_unsent_tpu_lease).await;
    harness.clock.advance(20);
    harness.record_reading(742_400, 5_000, None);
    judge_stored_readings(&harness).await;
    assert_eq!(harness.state(&gpu), Some(LeaseState::StopRequested));
    assert_eq!(g11_rows(&harness, &gpu), Vec::<String>::new());
}

#[tokio::test]
async fn two_active_lanes_without_a_runtime_list_both_stop_above_their_sum() {
    let (harness, gpu) = two_active_lanes().await;
    harness.clock.advance(20);
    harness.record_reading(742_400, 7_000, None);
    judge_stored_readings(&harness).await;
    for lease in [gpu.as_str(), "tpu"] {
        assert_eq!(harness.state(lease), Some(LeaseState::StopRequested), "{lease}");
        assert_eq!(g11_rows(&harness, lease), Vec::<String>::new(), "{lease}");
    }
}

// ---------------------------------------------------------------------------
// M2: a removal count that the ledger cannot read
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_unreadable_removal_count_blocks_each_provider_read() {
    let harness = Harness::calibrated().await;
    let lease = keep_running_lease(&harness).await;
    harness.orchestrator().step().await;
    harness.clock.sleep(300);
    harness.reaper().step(&harness.daemon).await.unwrap();
    assert_eq!(harness.state(&lease), Some(LeaseState::Unknown));

    ledger(&harness)
        .raw_connection()
        .execute_batch("ALTER TABLE ledger_state RENAME COLUMN removal_seq TO removal_seq_gone")
        .unwrap();
    let checks = "SELECT CAST(COUNT(*) AS TEXT) FROM colab_checks";
    let (requests, stored) = (harness.sim.requests().len(), text(&harness, checks));

    observe_profile(&harness.daemon, PROFILE).await.unwrap_err();
    harness.orchestrator().step().await;
    assert_eq!(harness.sim.requests().len(), requests);
    assert_eq!(text(&harness, checks), stored);
    assert_eq!(harness.state(&lease), Some(LeaseState::Unknown));
}

#[tokio::test]
async fn an_unreadable_removal_count_does_not_hold_back_a_delete() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    ledger(&harness)
        .raw_connection()
        .execute_batch("ALTER TABLE ledger_state RENAME COLUMN removal_seq TO removal_seq_gone")
        .unwrap();
    harness.stop(&lease).await;
    harness.stop_worker().step().await;
    assert!(harness.sim.runtime_names().is_empty());
}

#[tokio::test]
async fn an_unreadable_removal_count_defers_stop_worker_reads_after_delete() {
    let harness = Harness::calibrated().await;
    harness.sim.set_create_immediately(false);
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
    harness.orchestrator().step().await;
    assert_eq!(
        record(&harness, &lease).create.unwrap().state,
        ProviderOperationState::Accepted
    );

    harness.clock.advance(400);
    harness.stop(&lease).await;
    ledger(&harness)
        .raw_connection()
        .execute_batch("ALTER TABLE ledger_state RENAME COLUMN removal_seq TO removal_seq_gone")
        .unwrap();
    let deletes = harness.sim.requests_for(Route::DeleteRuntime).len();
    let gets = harness.sim.requests_for(Route::GetRuntime).len();
    let lists = harness.sim.requests_for(Route::ListRuntimes).len();
    let ops = harness.sim.requests_for(Route::GetOperation).len();

    harness.stop_worker().step().await;
    assert_eq!(
        harness.sim.requests_for(Route::DeleteRuntime).len(),
        deletes + 1
    );
    assert_eq!(harness.sim.requests_for(Route::GetRuntime).len(), gets);
    assert_eq!(harness.sim.requests_for(Route::ListRuntimes).len(), lists);
    assert_eq!(harness.sim.requests_for(Route::GetOperation).len(), ops);
    assert_eq!(
        record(&harness, &lease).create.unwrap().state,
        ProviderOperationState::Accepted
    );
    assert_eq!(
        ledger(&harness)
            .runtime_lease(&lease)
            .unwrap()
            .absent_confirmations,
        0
    );
}

// ---------------------------------------------------------------------------
// M4: an image change, then a sleep, then the first image again
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_first_image_needs_a_new_g4_after_an_image_change_and_a_sleep() {
    let harness = Harness::calibrated().await;
    harness.sim.set_image_version("sim-image-a");
    let lease = keep_running_lease(&harness).await;
    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    assert_eq!(g4_passes(&harness, &lease), 1);

    harness.sim.set_image_version("sim-image-b");
    let response = harness
        .send(PublicIpcRequest::ConnectRuntime {
            lease_id: lease.clone(),
        })
        .await;
    assert!(!response.ok);
    harness.sim.set_image_version("sim-image-a");
    harness.clock.sleep(300);
    harness.reaper().step(&harness.daemon).await.unwrap();
    assert_eq!(harness.state(&lease), Some(LeaseState::Unknown));

    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    // The earlier pass of image A does not count: the runtime showed image B since.
    assert_eq!(g4_passes(&harness, &lease), 2);
    assert!(!record(&harness, &lease).image_changed);
}

// ---------------------------------------------------------------------------
// M6: only the account's own hardware answer admits it
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_account_without_a_hardware_answer_gets_no_lease_on_the_shared_row() {
    let failed = Fault::Unavailable;
    let empty = Fault::Reply {
        status: 200,
        body: "{}".into(),
    };
    for fault in [failed, empty] {
        let mut harness =
            Harness::start_with(|sim| sim.inject(Route::RuntimeSpecs, fault.clone())).await;
        // The shared catalogue row says eligible, and this account has no answer of its own.
        harness.with_ledger(seed_l4_evidence).await;

        let response = request_runtime(&harness).await;
        assert!(is_refused(&response), "{fault:?}: {response:?}");
        let approval = harness.approve_calibration().await;
        let response = harness.start_calibration(&approval).await;
        assert!(is_refused(&response), "{fault:?}: {response:?}");

        harness.sim.clear_faults();
        admitted(request_runtime(&harness).await);
    }
}

// ---------------------------------------------------------------------------
// N1: an account read whose transaction is rolled back
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_rolled_back_account_read_admits_nothing_new_and_a_repeat_still_answers() {
    let harness = Harness::calibrated().await;
    let approval = harness.approve_runtime(600).await;
    let envelope = harness.envelope(Harness::runtime_request(&approval, 600));

    // The stored check is recent and successful, but the read before this request is lost.
    harness.refuse_writes("refuse_check", "BEFORE INSERT ON colab_checks");
    let response = harness.daemon.dispatch_v4(envelope.clone()).await;
    let PublicIpcPayload::Error { code, .. } = &response.payload else {
        panic!("admitted on an old check: {response:?}");
    };
    assert_eq!(code, "observation_not_saved");
    assert!(harness.snapshot().runtime_leases.is_empty());

    harness.allow_writes("refuse_check");
    let lease = admitted(harness.daemon.dispatch_v4(envelope.clone()).await);

    harness.refuse_writes("refuse_check", "BEFORE INSERT ON colab_checks");
    let requests = harness.sim.requests().len();
    let repeat = admitted(harness.daemon.dispatch_v4(envelope).await);
    assert_eq!(repeat, lease);
    // A repeat of an admitted request reads nothing from the provider.
    assert_eq!(harness.sim.requests().len(), requests);
}

#[tokio::test]
async fn a_failed_account_read_that_is_stored_refuses_with_its_reasons() {
    let harness = Harness::calibrated().await;
    harness.sim.inject(Route::CcuInfo, Fault::Unavailable);
    let response = request_runtime(&harness).await;
    assert!(is_refused(&response), "{response:?}");
}

// ---------------------------------------------------------------------------
// N2: nothing waits between the last deadline check and the create
// ---------------------------------------------------------------------------

/// An admitted lease, one step before its create request: either the first one or a repeat of
/// one whose answer was lost.
async fn before_a_create(harness: &Harness, repeat: bool) -> (String, &'static str, usize) {
    let lease = harness.reserved_lease(600).await;
    if !repeat {
        return (lease, "create request sent", 0);
    }
    harness
        .sim
        .inject_once(Route::CreateRuntime, Fault::Disconnect);
    harness.orchestrator().step().await;
    assert_eq!(creates(harness), 1);
    harness.clock.advance(15);
    (lease, "create request sent again", 1)
}

#[tokio::test]
async fn a_deadline_that_passes_while_the_send_is_recorded_sends_no_create() {
    for repeat in [false, true] {
        let harness = Harness::calibrated().await;
        let (lease, event, sent_before) = before_a_create(&harness, repeat).await;
        harness.advance_after(event, 600);
        harness.orchestrator().step().await;
        assert_eq!(creates(&harness), sent_before, "repeat: {repeat}");
        let expected = if repeat {
            LeaseState::StopRequested
        } else {
            LeaseState::Voided
        };
        assert_eq!(
            text(
                &harness,
                &format!("SELECT state FROM leases WHERE lease_id = '{lease}'")
            ),
            [expected.as_str()]
        );
    }
}

#[tokio::test]
async fn no_create_leaves_after_the_deadline_passed() {
    for repeat in [false, true] {
        let harness = Harness::calibrated().await;
        let (_, event, sent_before) = before_a_create(&harness, repeat).await;
        let at_expiry = Arc::new(AtomicUsize::new(usize::MAX));
        let (sim, seen) = (harness.sim.clone(), at_expiry.clone());
        // The first time read after the send record is the last deadline check. The clock moves
        // at the next one, which a writer reply before the request would cause.
        harness.advance_at(event, 1, 600, move || {
            seen.store(
                sim.requests_for(Route::CreateRuntime).len(),
                Ordering::SeqCst,
            );
        });
        harness.orchestrator().step().await;
        let at_expiry = at_expiry.load(Ordering::SeqCst);
        assert_ne!(at_expiry, usize::MAX, "the deadline never passed");
        assert_eq!(creates(&harness), at_expiry, "repeat: {repeat}");
        assert_eq!(at_expiry, sent_before + 1, "repeat: {repeat}");
    }
}
