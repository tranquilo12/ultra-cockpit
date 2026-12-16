//! Delete outcomes and the proof of absence.

mod common;

use std::time::Duration;

use common::Harness;
use ultra_provider::simulator::{Fault, QUOTA_PROJECT, Route};
use ultra_provider::{Absence, ColabTerminator, DeleteOutcome, ProviderError, Terminator};

const NAME: &str = "runtimes/uc-target";

async fn with_runtime(harness: Harness) -> (Harness, ColabTerminator) {
    harness.sim.add_runtime("uc-target", "VARIANT_GPU", "L4");
    let terminator = ColabTerminator::new(harness.config.clone()).unwrap();
    (harness, terminator)
}

#[tokio::test]
async fn delete_sends_no_allow_missing_and_no_body() {
    let (harness, terminator) = with_runtime(Harness::start().await).await;
    let session = harness.session().await;

    assert_eq!(
        terminator.delete_runtime(&session, NAME).await,
        Ok(DeleteOutcome::Accepted {
            operation_name: Some("operations/delete-uc-target".into())
        })
    );
    assert_eq!(
        terminator.delete_runtime(&session, NAME).await,
        Ok(DeleteOutcome::NotFoundAcceptanceUnobserved)
    );

    let requests = harness.sim.requests_for(Route::DeleteRuntime);
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert_eq!(request.method, "DELETE");
        assert_eq!(request.path, format!("/public/v1beta/{NAME}"));
        assert_eq!(request.query, "");
        assert!(!request.query.contains("allowMissing"));
        assert_eq!(request.body, "");
        assert_eq!(request.header("x-goog-user-project"), Some(QUOTA_PROJECT));
    }
}

#[tokio::test]
async fn an_empty_success_reply_is_accepted() {
    let (harness, terminator) = with_runtime(Harness::start().await).await;
    harness.sim.set_delete_reply_empty(true);
    let session = harness.session().await;

    assert_eq!(
        terminator.delete_runtime(&session, NAME).await,
        Ok(DeleteOutcome::Accepted {
            operation_name: None
        })
    );
}

#[tokio::test]
async fn delete_failures_are_errors_and_each_call_sends_once() {
    let short = Harness::with_request_timeout(Duration::from_millis(400)).await;
    let (harness, terminator) = with_runtime(short).await;
    let session = harness.session().await;
    let refuse = |status, rpc_status| Fault::Refuse { status, rpc_status };

    let retryable = [
        refuse(429, "RESOURCE_EXHAUSTED"),
        refuse(500, "INTERNAL"),
        Fault::Unavailable,
        Fault::Disconnect,
        Fault::Delay(Duration::from_secs(2)),
    ];
    for fault in retryable {
        harness.sim.inject_once(Route::DeleteRuntime, fault.clone());
        let error = terminator.delete_runtime(&session, NAME).await.unwrap_err();
        assert!(error.is_retryable(), "{fault:?}: {error:?}");
    }

    harness
        .sim
        .inject_once(Route::DeleteRuntime, refuse(403, "PERMISSION_DENIED"));
    let denied = terminator.delete_runtime(&session, NAME).await.unwrap_err();
    assert!(!denied.is_retryable(), "{denied:?}");

    harness
        .sim
        .inject_once(Route::DeleteRuntime, refuse(401, "UNAUTHENTICATED"));
    assert_eq!(
        terminator.delete_runtime(&session, NAME).await,
        Err(ProviderError::Unauthorized)
    );

    assert_eq!(harness.sim.requests_for(Route::DeleteRuntime).len(), 7);

    // A 200 is an acceptance even if the body names no operation. It is not an absence.
    harness.sim.inject_once(
        Route::DeleteRuntime,
        Fault::Reply {
            status: 200,
            body: "<html>".into(),
        },
    );
    assert_eq!(
        terminator.delete_runtime(&session, NAME).await,
        Ok(DeleteOutcome::Accepted {
            operation_name: None
        })
    );
    assert_eq!(
        terminator.verify_absent(&session, NAME).await,
        Absence::Present
    );

    // The server deleted the runtime, but the caller cannot know it.
    harness
        .sim
        .inject_once(Route::DeleteRuntime, Fault::LoseReply);
    let lost = terminator.delete_runtime(&session, NAME).await.unwrap_err();
    assert!(lost.is_retryable(), "{lost:?}");
    assert_eq!(
        terminator.verify_absent(&session, NAME).await,
        Absence::Absent
    );
}

#[tokio::test]
async fn absence_needs_a_404_and_a_complete_inventory_without_the_name() {
    let (harness, terminator) = with_runtime(Harness::start().await).await;
    let session = harness.session().await;

    assert_eq!(
        terminator.verify_absent(&session, NAME).await,
        Absence::Present
    );

    // An accepted delete is not an absence while the runtime remains.
    harness.sim.set_delete_ignored(true);
    assert!(matches!(
        terminator.delete_runtime(&session, NAME).await,
        Ok(DeleteOutcome::Accepted { .. })
    ));
    assert_eq!(
        terminator.verify_absent(&session, NAME).await,
        Absence::Present
    );

    // The direct read says 404, and the inventory still lists the name.
    harness.sim.inject_once(
        Route::GetRuntime,
        Fault::Refuse {
            status: 404,
            rpc_status: "NOT_FOUND",
        },
    );
    assert_eq!(
        terminator.verify_absent(&session, NAME).await,
        Absence::Present
    );

    harness.sim.set_delete_ignored(false);
    terminator.delete_runtime(&session, NAME).await.unwrap();
    assert_eq!(
        terminator.verify_absent(&session, NAME).await,
        Absence::Absent
    );

    for route in [Route::GetRuntime, Route::ListRuntimes] {
        for fault in [Fault::Unavailable, Fault::Disconnect] {
            harness.sim.inject_once(route, fault.clone());
            assert_eq!(
                terminator.verify_absent(&session, NAME).await,
                Absence::Incomplete,
                "{route:?} {fault:?}"
            );
        }
    }

    for request in harness.sim.requests_for(Route::GetRuntime) {
        assert!(request.query.starts_with("fields="), "{}", request.query);
    }
}

#[tokio::test]
async fn a_later_page_failure_keeps_absence_unproven() {
    let harness = Harness::start().await;
    for index in 0..4 {
        harness
            .sim
            .add_runtime(&format!("external-{index}"), "VARIANT_GPU", "L4");
    }
    harness.sim.set_page_size(2);
    let terminator = ColabTerminator::new(harness.config.clone()).unwrap();
    let session = harness.session().await;

    assert_eq!(
        terminator.verify_absent(&session, NAME).await,
        Absence::Absent
    );

    harness
        .sim
        .inject_after(Route::ListRuntimes, 1, Fault::Unavailable);
    assert_eq!(
        terminator.verify_absent(&session, NAME).await,
        Absence::Incomplete
    );
}

#[tokio::test]
async fn an_invalid_name_never_reaches_the_server() {
    let harness = Harness::start().await;
    let terminator = ColabTerminator::new(harness.config.clone()).unwrap();
    let session = harness.session().await;

    for name in ["runtimes/../x", "runtimes/a?allowMissing=true", "uc-target"] {
        assert_eq!(
            terminator.delete_runtime(&session, name).await,
            Err(ProviderError::InvalidArgument("runtime name")),
            "{name}"
        );
        assert_eq!(
            terminator.verify_absent(&session, name).await,
            Absence::Incomplete
        );
    }
    assert!(harness.sim.requests_for(Route::DeleteRuntime).is_empty());
    assert!(harness.sim.requests_for(Route::GetRuntime).is_empty());
}
