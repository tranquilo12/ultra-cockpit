//! Scenarios 4 to 6: ambiguous creates, stop faults and the automatic stops.

mod common;

use std::time::Duration;

use common::{Harness, L4, OWNER, PROFILE, T0, admitted};
use ultra_contract::{
    AccountReading, ColabAuth, ColabCheck, ColabInventory, ColabStage, PROTOCOL_VERSION_V4,
    PublicIpcEnvelope, PublicIpcPayload, PublicIpcRequest, StopStage,
};
use ultra_control::runtime::{DaemonHandle, RuntimeServices};
use ultra_control::stop_worker::StopWorker;
use ultra_domain::{AdmissionPolicy, LeaseState, MilliCu};
use ultra_engine::CockpitEngine;
use ultra_provider::simulator::{Fault, G4_FAIL_REPORT, KernelScript, Route};
use ultra_provider::{ColabTerminator, Terminator};
use ultra_store::{LedgerKind, LedgerWriter, OpenMode};

/// The create query holds `requestId` and `runtimeId`.
fn create_queries(harness: &Harness) -> Vec<String> {
    harness
        .sim
        .requests_for(Route::CreateRuntime)
        .into_iter()
        .map(|r| r.query)
        .collect()
}

/// A lease whose create request got no answer and made no runtime.
async fn ambiguous_lease(harness: &Harness, ttl_s: u64) -> String {
    let lease = harness.reserved_lease(ttl_s).await;
    harness
        .sim
        .inject_once(Route::CreateRuntime, Fault::Disconnect);
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Starting));
    assert!(harness.sim.runtime_names().is_empty());
    lease
}

#[tokio::test]
async fn path_a_sends_the_same_create_again_inside_120_s() {
    let harness = Harness::calibrated().await;
    let lease = ambiguous_lease(&harness, 3_600).await;

    // Too soon to send again.
    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    assert_eq!(create_queries(&harness).len(), 1);

    harness.clock.advance(10);
    orchestrator.step().await;
    let queries = create_queries(&harness);
    assert_eq!(queries.len(), 2);
    assert_eq!(queries[0], queries[1], "the same request and runtime IDs");
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    assert_eq!(harness.sim.runtime_names().len(), 1);
}

#[tokio::test]
async fn path_a_reconciles_a_409_already_exists() {
    let harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(3_600).await;
    // The create takes effect and its reply is lost.
    harness
        .sim
        .inject_once(Route::CreateRuntime, Fault::LoseReply);
    harness.orchestrator().step().await;
    assert_eq!(harness.sim.runtime_names().len(), 1);

    // The read fails once, so the daemon cannot see the runtime and sends the create again.
    harness.clock.advance(10);
    harness
        .sim
        .inject_once(Route::GetRuntime, Fault::Unavailable);
    harness.orchestrator().step().await;
    let queries = create_queries(&harness);
    assert_eq!(queries.len(), 2);
    assert_eq!(queries[0], queries[1]);
    assert_eq!(harness.sim.runtime_names().len(), 1, "409, so still one");
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
}

#[tokio::test]
async fn path_b_observes_the_runtime_and_stops_it_at_once_past_the_deadline() {
    let harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(600).await;
    harness
        .sim
        .inject_once(Route::CreateRuntime, Fault::LoseReply);
    harness.orchestrator().step().await;

    harness.clock.advance(600);
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    harness.stop_worker().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    assert!(harness.sim.runtime_names().is_empty());
    assert_eq!(create_queries(&harness).len(), 1, "no retry past a stop");
}

#[tokio::test]
async fn path_b_observes_a_runtime_that_answers_the_read() {
    let harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(3_600).await;
    harness
        .sim
        .inject_once(Route::CreateRuntime, Fault::LoseReply);
    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Starting));
    // The next tick looks for the runtime before it would send the create again.
    orchestrator.step().await;
    let view = harness.lease(&lease).unwrap();
    assert_eq!(view.state, LeaseState::Active);
    assert!(view.runtime_id.is_some());
    assert_eq!(create_queries(&harness).len(), 1);
}

#[tokio::test]
async fn path_c_needs_quiet_two_absences_and_a_person() {
    let harness = Harness::calibrated().await;
    let lease = ambiguous_lease(&harness, 3_600).await;
    let confirm = |harness: &Harness, lease: &str| {
        let request = PublicIpcRequest::ConfirmAmbiguousAbsent {
            lease_id: lease.to_string(),
            note: "checked in Colab".into(),
        };
        let daemon = harness.daemon.clone();
        let hash = request.canonical_request_hash().unwrap();
        async move {
            daemon
                .dispatch_v4(ultra_contract::PublicIpcEnvelope {
                    protocol_version: ultra_contract::PROTOCOL_VERSION_V4,
                    idempotency_key: uuid::Uuid::new_v4().to_string(),
                    caller: "test".into(),
                    human_auth: Some(ultra_contract::HumanAuthProof {
                        policy_nonce: "n".into(),
                        canonical_request_sha256: hash,
                        authenticated_wall_s: 0,
                        biometry_or_passcode: "test".into(),
                    }),
                    request,
                })
                .await
        }
    };

    // Past the retry window, the daemon only looks.
    harness.clock.advance(121);
    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    assert_eq!(create_queries(&harness).len(), 1);
    assert!(!confirm(&harness, &lease).await.ok, "quiet period not over");

    harness.clock.advance(60);
    assert!(!confirm(&harness, &lease).await.ok, "one absence only");
    orchestrator.step().await;
    assert_eq!(create_queries(&harness).len(), 1);
    assert!(
        harness.alert().contains("confirm its absence"),
        "{}",
        harness.alert()
    );
    assert_eq!(harness.state(&lease), Some(LeaseState::Starting));

    let response = confirm(&harness, &lease).await;
    assert!(response.ok, "{:?}", response.payload);
    // Not VOIDED: it cools down and settles.
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));

    harness.clock.advance(1_200);
    assert_eq!(harness.settle().await, [lease.clone()]);
    // The balance did not move, so the estimate stays held.
    let snapshot = harness.snapshot();
    let settlement = snapshot.settlements[0].clone();
    assert_eq!(settlement.resolved_wall_s, None);
    assert!(settlement.unresolved_mcu > MilliCu::ZERO);

    let response = harness
        .send(PublicIpcRequest::ClearUnresolvedHold {
            settlement_id: settlement.settlement_id,
            note: "no charge in Colab".into(),
        })
        .await;
    assert!(response.ok, "{:?}", response.payload);
    let snapshot = harness.snapshot();
    assert!(snapshot.settlements[0].resolved_wall_s.is_some());
    assert!(
        snapshot
            .owner_monthly_usage
            .iter()
            .all(|u| u.colab_unresolved_mcu == MilliCu::ZERO)
    );

    // The ledger never claimed that the provider refused the create.
    let mut harness = harness;
    let refusals: i64 = harness
        .with_ledger(|writer| {
            writer
                .raw_connection()
                .query_row(
                    "SELECT SUM(definite_non_creating_refusal) FROM provider_operations",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        })
        .await;
    assert_eq!(refusals, 0);
}

#[tokio::test]
async fn three_failed_deletes_raise_an_alert_that_the_fourth_clears() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    for _ in 0..3 {
        harness
            .sim
            .inject_once(Route::DeleteRuntime, Fault::Unavailable);
    }
    harness.stop(&lease).await;

    let mut worker = harness.stop_worker();
    let deletes = |harness: &Harness| harness.sim.requests_for(Route::DeleteRuntime).len();
    worker.step().await;
    assert_eq!(deletes(&harness), 1);
    // Not due again for 1 s.
    worker.step().await;
    assert_eq!(deletes(&harness), 1);

    harness.clock.advance(1);
    worker.step().await;
    assert!(harness.alert().is_empty(), "two failures");
    harness.clock.advance(2);
    worker.step().await;
    assert_eq!(deletes(&harness), 3);
    assert!(
        harness.alert().contains("Stop not confirmed"),
        "{}",
        harness.alert()
    );
    let timeline = harness.timeline(&lease);
    assert!(timeline.manual_action_required);
    assert_eq!(timeline.attempts, 3);
    assert!(timeline.provider_acceptance_not_observed);
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));

    harness.clock.advance(3);
    worker.step().await;
    assert_eq!(deletes(&harness), 3, "the third wait is 4 s");
    harness.clock.advance(1);
    worker.step().await;
    assert_eq!(deletes(&harness), 4);
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    assert!(harness.alert().is_empty(), "{}", harness.alert());
    assert!(!harness.timeline(&lease).manual_action_required);
}

#[tokio::test]
async fn a_404_delete_needs_a_404_read_and_a_complete_list() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;

    // Something else removed the runtime.
    let provider = harness.provider();
    let account = harness.snapshot().accounts[0].profile.clone();
    let session = provider.session(&account, None).await.unwrap();
    let other: ColabTerminator = provider.new_terminator().unwrap();
    let name = harness.sim.runtime_names().remove(0);
    other.delete_runtime(&session, &name).await.unwrap();

    harness
        .sim
        .inject_once(Route::ListRuntimes, Fault::Unavailable);
    harness.stop(&lease).await;
    let mut worker = harness.stop_worker();
    worker.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    assert!(harness.timeline(&lease).provider_acceptance_not_observed);
    assert!(
        !harness
            .stages(&lease)
            .contains(&StopStage::RemovalConfirmed)
    );

    harness.clock.advance(1);
    worker.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    let timeline = harness.timeline(&lease);
    assert!(timeline.provider_acceptance_not_observed);
    // A later stage never stands in for the acceptance that was not seen.
    assert!(
        !harness
            .stages(&lease)
            .contains(&StopStage::ProviderAccepted)
    );
    assert!(
        harness
            .stages(&lease)
            .contains(&StopStage::RemovalConfirmed)
    );
}

#[tokio::test]
async fn a_restart_resumes_a_stop_that_was_in_flight() {
    let mut harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    harness.stop(&lease).await;

    harness
        .sim
        .inject_once(Route::DeleteRuntime, Fault::Delay(Duration::from_secs(60)));
    let mut worker = harness.stop_worker();
    let cut = tokio::time::timeout(Duration::from_millis(700), worker.step()).await;
    assert!(cut.is_err(), "the delete must still be in flight");
    drop(worker);

    let status: String = harness
        .with_ledger(|writer| {
            writer
                .raw_connection()
                .query_row(
                    "SELECT status FROM effect_outbox WHERE effect_kind = 'UNASSIGN_RUNTIME'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        })
        .await;
    assert_eq!(status, "DISPATCHED");
    assert_eq!(harness.sim.runtime_names().len(), 1);

    // No new request from anyone: the new daemon finds the stop in its ledger.
    harness.stop_worker().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::Settling));
    assert!(harness.sim.runtime_names().is_empty());
}

#[tokio::test]
async fn blindness_alerts_at_60_s_and_stops_at_900_s() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    harness.sim.inject(Route::CcuInfo, Fault::Unavailable);
    // The reaper watches from the start of the daemon.
    let mut reaper = harness.reaper();
    reaper.step(&harness.daemon).await.unwrap();

    harness.clock.advance(59);
    reaper.step(&harness.daemon).await.unwrap();
    assert!(harness.alert().is_empty(), "{}", harness.alert());

    harness.clock.advance(1);
    reaper.step(&harness.daemon).await.unwrap();
    assert!(
        harness.alert().contains("No verified account reading"),
        "{}",
        harness.alert()
    );
    assert!(
        harness
            .snapshot()
            .recent_events
            .iter()
            .any(|e| e.severity == "CRITICAL" && e.summary.starts_with("Blindness alert"))
    );
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));

    harness.clock.advance(839);
    reaper.step(&harness.daemon).await.unwrap();
    assert_eq!(harness.state(&lease), Some(LeaseState::Active), "899 s");
    harness.clock.advance(1);
    reaper.step(&harness.daemon).await.unwrap();
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
}

#[tokio::test]
async fn either_deadline_clock_stops_a_lease() {
    // The wall clock reaches the deadline.
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(600).await;
    let mut reaper = harness.reaper();
    harness.clock.advance(599);
    reaper.step(&harness.daemon).await.unwrap();
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    harness.clock.advance(1);
    reaper.step(&harness.daemon).await.unwrap();
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));

    // The wall clock is set back; the continuous clock still counts.
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(600).await;
    let mut reaper = harness.reaper();
    harness.clock.advance_without_wall(600);
    assert!(harness.now() < harness.lease(&lease).unwrap().deadline_wall_s.unwrap());
    reaper.step(&harness.daemon).await.unwrap();
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));

    // A lease that never started is voided at its deadline.
    let harness = Harness::calibrated().await;
    let lease = harness.reserved_lease(600).await;
    harness.clock.advance(600);
    harness.reaper().step(&harness.daemon).await.unwrap();
    assert_eq!(harness.state(&lease), None);
    assert!(create_queries(&harness).is_empty());
}

#[tokio::test]
async fn stop_all_needs_the_exact_set_of_open_leases() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    let stop_all = |ids: Vec<String>| PublicIpcRequest::StopAllConfirmed {
        expected_lease_ids: ids,
        reason: "test".into(),
    };
    for stale in [vec![], vec![lease.clone(), "lease-gone".into()]] {
        let response = harness.send(stop_all(stale)).await;
        assert!(!response.ok);
    }
    assert_eq!(harness.state(&lease), Some(LeaseState::Active));
    let response = harness.send(stop_all(vec![lease.clone()])).await;
    assert!(matches!(
        response.payload,
        PublicIpcPayload::StopAccepted { .. }
    ));
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    // Hardware and reservation stay visible until the release.
    assert_eq!(harness.lease(&lease).unwrap().hardware_key, L4);
}

#[tokio::test]
async fn a_replayed_request_admits_one_lease() {
    let harness = Harness::calibrated().await;
    let approval = harness.approve_runtime(600).await;
    let request = Harness::runtime_request(&approval, 600);
    let envelope = ultra_contract::PublicIpcEnvelope {
        protocol_version: ultra_contract::PROTOCOL_VERSION_V4,
        idempotency_key: "same-key".into(),
        caller: "test".into(),
        human_auth: None,
        request,
    };
    let first = admitted(harness.daemon.dispatch_v4(envelope.clone()).await);
    let second = admitted(harness.daemon.dispatch_v4(envelope).await);
    assert_eq!(first, second);
    assert_eq!(harness.snapshot().runtime_leases.len(), 1);
}

/// The balance that [`Harness::start`] read. The first seeded reading is the same, so that no
/// reading of the window shows a deposit: a balance that rose proves no use.
const START_MCU: i64 = 742_500;

/// Two released leases of one account whose windows overlap, a GPU and a TPU. The rows go in
/// directly, because the simulator offers no eligible TPU.
fn seed_overlapping(writer: &mut LedgerWriter, tpu_state: &str, balance_after: i64) {
    let subject = writer
        .list_accounts()
        .unwrap()
        .into_iter()
        .find(|a| a.profile_id == PROFILE)
        .and_then(|a| a.verified_subject_id)
        .unwrap();
    for (id, lane, accelerator, hardware, state, rate, created, released) in [
        (
            "gpu",
            "GPU",
            "L4",
            L4,
            "SETTLING",
            2_977,
            T0 - 2_000,
            Some(T0 - 1_500),
        ),
        (
            "tpu",
            "TPU",
            "TPU v5e-1",
            "VARIANT_TPU/V5E1/SHAPE_STANDARD",
            tpu_state,
            3_554,
            T0 - 1_800,
            (tpu_state == "SETTLING").then_some(T0 - 1_300),
        ),
    ] {
        let released = released.map_or("NULL".to_string(), |at| at.to_string());
        writer
            .raw_connection()
            .execute(
                &format!(
                    "INSERT INTO leases(lease_id, idempotency_key, owner_id, lane, accelerator,
                        state, rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s,
                        release_confirmed_wall_s, job_label, profile_id, verified_subject_id,
                        hardware_key, deadline_wall_s)
                     VALUES ('{id}', '{id}', '{OWNER}', '{lane}', '{accelerator}', '{state}',
                        {rate}, 3600, 960, 7000, {created}, {released}, 'test', '{PROFILE}',
                        '{subject}', '{hardware}', {})",
                    T0 + 3_600
                ),
                [],
            )
            .unwrap();
    }
    for (wall_s, balance) in [(T0 - 2_100, START_MCU), (T0, balance_after)] {
        writer
            .record_colab_check(&ColabCheck {
                checked_wall_s: wall_s,
                auth: ColabAuth::Oauth,
                account_id: Some(subject.clone()),
                stage: ColabStage::Usage,
                issue: None,
                reading: Some(AccountReading {
                    observed_wall_s: wall_s,
                    balance_mcu: MilliCu(balance),
                    rate_mcu_h: MilliCu::ZERO,
                    active_assignments: 0,
                }),
                inventory: ColabInventory::default(),
            })
            .unwrap();
    }
}

#[tokio::test]
async fn overlapping_leases_settle_as_one_window() {
    // Estimates: 2,977 x 500 / 3,600 = 414 mCU and 3,554 x 500 / 3,600 = 494 mCU.
    let mut harness = Harness::start().await;
    harness
        .with_ledger(|w| seed_overlapping(w, "SETTLING", START_MCU - 454))
        .await;
    let mut released = harness.settle().await;
    released.sort();
    assert_eq!(released, ["gpu", "tpu"]);
    let mut settled: Vec<(String, i64)> = harness
        .snapshot()
        .settlements
        .into_iter()
        .map(|s| (s.lease_id, s.settled_mcu.0))
        .collect();
    settled.sort();
    // 454 of 908 estimated: each lease pays half of its estimate.
    assert_eq!(settled, [("gpu".into(), 207), ("tpu".into(), 247)]);

    // Use above both estimates belongs to no project.
    let mut harness = Harness::start().await;
    harness
        .with_ledger(|w| seed_overlapping(w, "SETTLING", START_MCU - 1_000))
        .await;
    assert_eq!(harness.settle().await.len(), 2);
    let booked: i64 = harness
        .snapshot()
        .settlements
        .iter()
        .map(|s| s.settled_mcu.0)
        .sum();
    assert_eq!(booked, 908);
    let unattributed: i64 = harness
        .with_ledger(|w| {
            w.raw_connection()
                .query_row(
                    "SELECT SUM(unattributed_mcu) FROM subject_monthly_unattributed",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
        })
        .await;
    assert_eq!(unattributed, 92);
}

#[tokio::test]
async fn a_running_lease_holds_back_the_settlement_that_it_overlaps() {
    let mut harness = Harness::start().await;
    harness
        .with_ledger(|w| seed_overlapping(w, "ACTIVE", START_MCU - 1_500))
        .await;
    assert!(harness.settle().await.is_empty());
    assert_eq!(harness.state("gpu"), Some(LeaseState::Settling));
}

#[tokio::test]
async fn a_failed_or_unfinished_g4_probe_stops_the_runtime_before_any_attach() {
    let harness = Harness::calibrated().await;
    harness
        .sim
        .set_kernel_script(KernelScript::Report(G4_FAIL_REPORT.into()));
    let lease = harness.reserved_lease(3_600).await;
    harness.orchestrator().step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
    assert!(harness.lease(&lease).unwrap().runtime_id.is_some());

    let harness = Harness::calibrated().await;
    harness
        .sim
        .set_kernel_script(KernelScript::Raise("OSError"));
    let lease = harness.reserved_lease(3_600).await;
    let mut orchestrator = harness.orchestrator();
    orchestrator.step().await;
    orchestrator.step().await;
    assert_eq!(
        harness.state(&lease),
        Some(LeaseState::Starting),
        "retrying"
    );
    orchestrator.step().await;
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
}

#[tokio::test]
async fn without_provider_access_a_stop_is_recorded_and_reported_as_not_sent() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    let db = harness.db.clone();
    harness.daemon.shutdown().await;
    let writer =
        LedgerWriter::open_file_with_kind(&db, OpenMode::ExistingOnly, LedgerKind::Simulation, T0)
            .unwrap();
    let daemon = DaemonHandle::spawn_runtime(
        CockpitEngine::new(writer, AdmissionPolicy::default()),
        RuntimeServices {
            clock: harness.clock.clone(),
            provider: None,
        },
        None,
    )
    .unwrap();
    let send = |request: PublicIpcRequest| {
        daemon.dispatch_v4(PublicIpcEnvelope {
            protocol_version: PROTOCOL_VERSION_V4,
            idempotency_key: uuid::Uuid::new_v4().to_string(),
            caller: "test".into(),
            human_auth: None,
            request,
        })
    };
    let response = send(Harness::runtime_request("appr-none", 600)).await;
    assert!(matches!(
        response.payload,
        PublicIpcPayload::Error { ref code, .. } if code == "runtime_disabled"
    ));
    let response = send(PublicIpcRequest::StopSelected {
        lease_ids: vec![lease],
        reason: "test".into(),
    })
    .await;
    assert!(response.ok, "{:?}", response.payload);
    let alert = daemon
        .latest_snapshot()
        .stop_worker_alert
        .unwrap_or_default();
    assert!(alert.contains("not sent"), "{alert}");
    assert!(StopWorker::new(daemon.clone()).unwrap().is_none());
    assert_eq!(harness.sim.requests_for(Route::DeleteRuntime).len(), 0);
}

#[tokio::test]
async fn a_client_key_cannot_block_an_automatic_stop() {
    let harness = Harness::calibrated().await;
    let first = harness.active_lease(600).await;
    // A client uses the key that the reaper uses for this lease, for another command.
    let response = harness
        .daemon
        .dispatch_v4(PublicIpcEnvelope {
            protocol_version: PROTOCOL_VERSION_V4,
            idempotency_key: format!("reaper-deadline:{first}"),
            caller: "test".into(),
            human_auth: None,
            request: PublicIpcRequest::StopAllConfirmed {
                expected_lease_ids: vec![first.clone()],
                reason: "test".into(),
            },
        })
        .await;
    assert!(response.ok, "{:?}", response.payload);

    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(600).await;
    let key = format!("reaper-deadline:{lease}");
    let response = harness
        .daemon
        .dispatch_v4(PublicIpcEnvelope {
            protocol_version: PROTOCOL_VERSION_V4,
            idempotency_key: key,
            caller: "test".into(),
            human_auth: None,
            request: PublicIpcRequest::StopSelected {
                lease_ids: vec!["lease-that-does-not-exist".into()],
                reason: "test".into(),
            },
        })
        .await;
    assert!(!response.ok);
    harness.clock.advance(600);
    harness.reaper().step(&harness.daemon).await.unwrap();
    assert_eq!(harness.state(&lease), Some(LeaseState::StopRequested));
}
