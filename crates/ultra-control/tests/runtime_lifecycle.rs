//! Scenarios 1 to 3: the production lifecycle, calibration C1, and stops around the create.

mod common;

use std::time::Duration;

use common::{Harness, L4, OWNER, T0, admitted};
use ultra_contract::{
    ApprovalKind, IpcPayload, IpcResponse, KillOutcome, PublicIpcPayload, PublicIpcRequest,
    StopStage, decode_postcard_payload,
};
use ultra_domain::{LeaseState, MilliCu};
use ultra_provider::simulator::{Fault, Route};
use ultra_provider::{CANONICAL_C1_DIAGNOSTIC_SCRIPT, ColabTerminator, Terminator};

#[tokio::test]
async fn a_production_lease_runs_from_approval_to_settlement() {
    let harness = Harness::calibrated().await;

    let approval = harness.approve_runtime(3_600).await;
    assert_eq!(harness.snapshot().pending_approvals.len(), 1);
    let lease = admitted(
        harness
            .send(Harness::runtime_request(&approval, 3_600))
            .await,
    );
    // Admission consumes a production approval at once.
    assert!(harness.snapshot().pending_approvals.is_empty());
    let view = harness.lease(&lease).unwrap();
    assert_eq!(view.state, LeaseState::Reserved);
    assert_eq!(view.rate_max_mcu_h, MilliCu(2_977));
    // 2,977 mCU/h over 3,600 s of TTL and the 5,400 s tail before G1 to G3 pass.
    assert_eq!(view.reserved_mcu, MilliCu(7_443));
    assert_eq!(view.deadline_wall_s, Some(T0 + 3_600));
    assert!(harness.sim.requests_for(Route::CreateRuntime).is_empty());

    harness.orchestrator().step().await;
    let view = harness.lease(&lease).unwrap();
    assert_eq!(view.state, LeaseState::Active);
    assert_eq!(view.image_version.as_deref(), Some("sim-image-1"));
    let runtime = view.runtime_id.unwrap();
    assert_eq!(harness.sim.runtime_names(), [format!("runtimes/{runtime}")]);
    let creates = harness.sim.requests_for(Route::CreateRuntime);
    assert_eq!(creates.len(), 1);
    assert!(creates[0].query.contains(&format!("runtimeId={runtime}")));
    // G4 ran the fixed program before the lease became active, and left no kernel.
    assert_eq!(
        harness.sim.executed_code(),
        [CANONICAL_C1_DIAGNOSTIC_SCRIPT]
    );
    assert_eq!(harness.sim.open_kernels(), 0);

    // The runtime burns for 700 s.
    harness.clock.advance(700);
    harness.sim.set_usage(742.3, 2.0, 1);
    harness.orchestrator().step().await;

    let response = harness.stop(&lease).await;
    assert!(matches!(
        response.payload,
        PublicIpcPayload::StopAccepted {
            outcome: KillOutcome::StopRequested,
            ..
        }
    ));
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    assert_eq!(
        harness.stages(&lease),
        [StopStage::StopRequested, StopStage::StopRecorded]
    );

    harness.clock.advance(2);
    harness.stop_worker().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    assert!(harness.snapshot().accounts[0].g1_passed);
    assert!(harness.sim.runtime_names().is_empty());
    assert_eq!(
        harness.stages(&lease),
        [
            StopStage::StopRequested,
            StopStage::StopRecorded,
            StopStage::ProviderAccepted,
            StopStage::RemovalConfirmed,
        ]
    );
    let timeline = harness.timeline(&lease);
    assert!(!timeline.provider_acceptance_not_observed);
    assert!(!timeline.manual_action_required);
    assert_eq!(timeline.cooldown_remaining_s, Some(1_200));
    assert!(harness.settle().await.is_empty(), "inside the cooldown");

    harness.clock.advance(1_200);
    harness.sim.set_usage(742.2, 0.0, 0);
    assert_eq!(harness.settle().await, [lease.clone()]);
    assert_eq!(harness.state(&lease), None);
    let timeline = harness.timeline(&lease);
    assert_eq!(
        timeline.events.iter().map(|e| e.stage).collect::<Vec<_>>(),
        StopStage::ALL
    );
    assert!(
        timeline
            .events
            .windows(2)
            .all(|e| e[0].wall_s <= e[1].wall_s)
    );

    // 742.5 to 742.2 CU is 300 mCU, below the estimate of 2,977 x 702 / 3,600 = 581 mCU.
    let snapshot = harness.snapshot();
    let settlement = &snapshot.settlements[0];
    assert_eq!(settlement.estimated_mcu, MilliCu(581));
    assert_eq!(settlement.observed_delta_mcu, Some(MilliCu(300)));
    assert_eq!(settlement.settled_mcu, MilliCu(300));
    assert_eq!(settlement.unresolved_mcu, MilliCu::ZERO);
    assert!(settlement.resolved_wall_s.is_some());
    let usage = snapshot
        .owner_monthly_usage
        .iter()
        .find(|u| u.owner_id == OWNER)
        .unwrap();
    assert_eq!(usage.month, "2026-12");
    assert_eq!(usage.colab_settled_mcu, MilliCu(300));
    assert_eq!(usage.colab_reserved_mcu, MilliCu::ZERO);
    assert_eq!(usage.colab_remaining_mcu, MilliCu(50_000 - 300));
    // An isolated run over 600 s with a balance change renews G1 and G11.
    let account = &snapshot.accounts[0];
    assert!(account.g1_passed && account.g11_passed);

    // The new fields survive the positional wire format.
    let bundle = harness.daemon.latest_snapshot_bundle();
    let decoded: IpcResponse = decode_postcard_payload(&bundle.ipc_snapshot_postcard[6..]).unwrap();
    let IpcPayload::Snapshot(decoded) = decoded.payload else {
        panic!("not a snapshot");
    };
    assert_eq!(decoded, bundle.snapshot);
}

#[tokio::test]
async fn calibration_measures_the_rate_then_stops_and_settles() {
    let harness = Harness::start().await;
    let catalog = |harness: &Harness| {
        harness
            .snapshot()
            .hardware_catalog
            .into_iter()
            .find(|item| item.hardware_key == L4)
            .unwrap()
    };
    assert!(catalog(&harness).eligible);
    assert!(!catalog(&harness).allocatable);

    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);
    let view = harness.lease(&lease).unwrap();
    assert_eq!(view.rate_max_mcu_h, MilliCu(18_000));
    assert_eq!(view.reserved_mcu, MilliCu(33_000));
    // Not consumed until the provider answers the create.
    assert_eq!(harness.snapshot().pending_approvals.len(), 1);

    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    assert!(harness.snapshot().pending_approvals.is_empty());
    assert_eq!(
        harness.sim.executed_code(),
        [CANONICAL_C1_DIAGNOSTIC_SCRIPT]
    );
    assert!(!harness.snapshot().accounts[0].g1_passed);
    assert!(!harness.snapshot().accounts[0].g11_passed);

    harness.clock.advance(599);
    harness.sim.set_usage(741.7, 2.5, 1);
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active), "599 s");

    harness.clock.advance(21);
    orchestrator.step().await;
    // 800 mCU in 620 s is 4,646 mCU/h; with the 15 % margin, 5,343 mCU/h.
    let item = catalog(&harness);
    assert_eq!(item.calibrated_rate_mcu_h, Some(MilliCu(5_343)));
    assert_eq!(item.observed_vram_mb, Some(23_034));
    assert!(item.allocatable);
    assert!(harness.snapshot().accounts[0].g11_passed);
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));

    harness.stop_worker().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    assert!(harness.snapshot().accounts[0].g1_passed);
    harness.clock.advance(1_200);
    harness.sim.set_usage(741.5, 0.0, 0);
    assert_eq!(harness.settle().await, [lease.clone()]);
    assert_eq!(
        harness.snapshot().settlements[0].settled_mcu,
        MilliCu(1_000)
    );
}

#[tokio::test]
async fn a_capacity_refusal_voids_the_lease_and_keeps_the_calibration_approval() {
    let harness = Harness::start().await;
    let approval = harness.approve_calibration().await;

    // The provider client calls a 429 ambiguous; the daemon also checks that nothing exists.
    for status in [429, 403] {
        harness.sim.inject_once(
            Route::CreateRuntime,
            Fault::Refuse {
                status,
                rpc_status: "RESOURCE_EXHAUSTED",
            },
        );
        let lease = admitted(harness.start_calibration(&approval).await);
        harness.orchestrator().step().await;
        assert_eq!(harness.state(&lease), None, "HTTP {status}: voided");
        let pending = harness.snapshot().pending_approvals;
        assert_eq!(pending.len(), 1, "HTTP {status}");
        assert_eq!(pending[0].kind, ApprovalKind::Calibration);
    }
    assert!(harness.snapshot().settlements.is_empty());
    assert!(harness.sim.executed_code().is_empty());

    // The same approval serves the retry, and the accepted create uses it up.
    let lease = admitted(harness.start_calibration(&approval).await);
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    assert!(harness.snapshot().pending_approvals.is_empty());
}

#[tokio::test]
async fn a_stop_before_the_send_voids_the_lease_and_no_create_goes_out() {
    let harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(3_600).await;
    let response = harness.stop(&lease).await;
    assert!(matches!(
        response.payload,
        PublicIpcPayload::StopAccepted {
            outcome: KillOutcome::Settled,
            ..
        }
    ));
    assert_eq!(harness.state(&lease), None);
    harness.orchestrator().step().await;
    harness.stop_worker().step().await;
    assert!(harness.sim.requests_for(Route::CreateRuntime).is_empty());
    assert!(harness.sim.requests_for(Route::DeleteRuntime).is_empty());
    assert_eq!(
        harness.stages(&lease),
        [StopStage::StopRequested, StopStage::StopRecorded]
    );

    // A cancelled calibration needs a new approval.
    let harness = Harness::start().await;
    let approval = harness.approve_calibration().await;
    let lease = admitted(harness.start_calibration(&approval).await);
    harness.stop(&lease).await;
    assert!(harness.snapshot().pending_approvals.is_empty());
    let again = harness.start_calibration(&approval).await;
    assert!(!again.ok, "{:?}", again.payload);
}

#[tokio::test]
async fn a_sent_create_cannot_be_voided_and_its_late_runtime_is_deleted() {
    let harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(3_600).await;

    // The daemon stops the step while the create request is on the wire.
    harness
        .sim
        .inject_once(Route::CreateRuntime, Fault::Delay(Duration::from_secs(60)));
    let mut orchestrator = harness.orchestrator();
    let cut = tokio::time::timeout(Duration::from_millis(700), orchestrator.step()).await;
    assert!(cut.is_err(), "the create must still be in flight");
    let creates = harness.sim.requests_for(Route::CreateRuntime);
    assert_eq!(creates.len(), 1);
    let runtime = creates[0]
        .query
        .split('&')
        .find_map(|pair| pair.strip_prefix("runtimeId="))
        .unwrap()
        .to_string();

    harness.stop(&lease).await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));

    // Nothing to delete yet. Absence alone must not release the lease.
    let mut worker = harness.stop_worker();
    worker.step().await;
    assert_eq!(harness.sim.requests_for(Route::DeleteRuntime).len(), 1);
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    assert!(harness.timeline(&lease).provider_acceptance_not_observed);
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));

    // The create lands late. The accepted delete proves that it existed.
    harness.sim.add_runtime(&runtime, "VARIANT_GPU", "L4");
    harness.clock.advance(5);
    worker.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    assert!(harness.sim.runtime_names().is_empty());
    assert!(!harness.timeline(&lease).provider_acceptance_not_observed);
    assert_eq!(harness.sim.requests_for(Route::CreateRuntime).len(), 1);
}

#[tokio::test]
async fn a_sleep_gap_stops_a_lease_that_stops_on_sleep() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    harness.clock.sleep(300);
    harness.reaper().step(&harness.daemon).await.unwrap();
    assert_eq!(harness.state(&lease), Some(LeaseState::Unknown));
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    harness.stop_worker().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    assert!(harness.snapshot().accounts[0].g1_passed);

    let response = harness
        .send(PublicIpcRequest::ClearReconciliation {
            note: "runtime deleted".into(),
        })
        .await;
    assert!(response.ok, "{:?}", response.payload);
    assert!(!harness.snapshot().reconciliation_pending);
    // The provider session is read once more, and no stray runtime is left behind.
    let provider = harness.provider();
    let account = harness.snapshot().accounts[0].profile.clone();
    let session = provider.session(&account, None).await.unwrap();
    let terminator: ColabTerminator = provider.new_terminator().unwrap();
    assert_eq!(
        terminator.verify_absent(&session, "runtimes/uc-none").await,
        ultra_provider::Absence::Absent
    );
}
