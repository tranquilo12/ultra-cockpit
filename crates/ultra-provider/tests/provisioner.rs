//! Create, the refusal table, lost replies and operations.

mod common;

use std::time::Duration;

use common::{Harness, create_request, l4};
use serde_json::{Value, json};
use ultra_provider::simulator::{Fault, QUOTA_PROJECT, Route};
use ultra_provider::{
    ColabObserver, ColabProvisioner, CreateOutcome, CreateRequest, DEFAULT_PINNED_RUNTIME_VERSION,
    Observer, OperationState, ProviderError, Provisioner,
};
use uuid::Uuid;

fn provisioner(harness: &Harness) -> ColabProvisioner {
    ColabProvisioner::new(harness.config.clone()).unwrap()
}

#[tokio::test]
async fn create_sends_the_identifiers_and_the_operation_completes() {
    let harness = Harness::start().await;
    let session = harness.session().await;
    let provisioner = provisioner(&harness);
    let request = create_request();
    let runtime = format!("runtimes/{}", request.runtime_id);

    let outcome = provisioner
        .create_runtime(&session, &request)
        .await
        .unwrap();

    let CreateOutcome::OperationStarted {
        operation_name,
        runtime_name,
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert_eq!(runtime_name, runtime);
    let sent = &harness.sim.requests_for(Route::CreateRuntime)[0];
    assert_eq!(
        sent.query,
        format!(
            "requestId={}&runtimeId={}",
            request.request_id, request.runtime_id
        )
    );
    assert_eq!(sent.header("x-goog-user-project"), Some(QUOTA_PROJECT));
    assert_eq!(
        serde_json::from_str::<Value>(&sent.body).unwrap(),
        json!({
            "runtimeSpec": {
                "variant": "VARIANT_GPU", "accelerator": "L4", "shape": "SHAPE_STANDARD"
            },
            "version": DEFAULT_PINNED_RUNTIME_VERSION
        })
    );

    assert_eq!(
        provisioner.poll_operation(&session, &operation_name).await,
        Ok(OperationState::Pending)
    );
    harness.sim.finish_operation(&operation_name, None);
    let state = provisioner
        .poll_operation(&session, &operation_name)
        .await
        .unwrap();
    let OperationState::Succeeded(Some(resource)) = state else {
        panic!("{state:?}");
    };
    assert_eq!(resource.name, runtime);
    assert_eq!(resource.spec, l4());

    let read = provisioner.get_runtime(&session, &runtime).await.unwrap();
    assert_eq!(read.map(|r| r.name), Some(runtime));
    let get = &harness.sim.requests_for(Route::GetRuntime)[0];
    assert!(get.query.starts_with("fields="), "{}", get.query);
    assert_eq!(
        provisioner
            .get_runtime(&session, "runtimes/uc-absent")
            .await,
        Ok(None)
    );
}

#[tokio::test]
async fn an_immediate_reply_gives_the_runtime_without_its_connection_information() {
    let harness = Harness::start().await;
    harness.sim.set_create_immediately(true);
    let session = harness.session().await;
    let request = create_request();

    let outcome = provisioner(&harness)
        .create_runtime(&session, &request)
        .await
        .unwrap();

    let CreateOutcome::ImmediateRuntime(resource) = &outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(resource.name, format!("runtimes/{}", request.runtime_id));
    assert!(!format!("{outcome:?}").contains("sim-proxy-token"));
}

#[tokio::test]
async fn a_lost_create_reply_is_ambiguous_and_the_runtime_exists() {
    let harness = Harness::start().await;
    let session = harness.session().await;
    let provisioner = provisioner(&harness);
    let request = create_request();
    harness
        .sim
        .inject_once(Route::CreateRuntime, Fault::LoseReply);

    let outcome = provisioner
        .create_runtime(&session, &request)
        .await
        .unwrap();

    assert!(
        matches!(outcome, CreateOutcome::Ambiguous { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        harness.sim.requests_for(Route::CreateRuntime).len(),
        1,
        "the client must not send a create twice"
    );
    let inventory = ColabObserver::new(harness.config.clone())
        .unwrap()
        .runtime_inventory(&session)
        .await
        .unwrap();
    assert_eq!(inventory.len(), 1);
    assert_eq!(
        inventory[0].name,
        format!("runtimes/{}", request.runtime_id)
    );

    // A second attempt with the same ID shows that the first one took effect.
    assert_eq!(
        provisioner.create_runtime(&session, &request).await,
        Ok(CreateOutcome::AlreadyExists)
    );
}

#[tokio::test]
async fn only_a_listed_status_on_400_or_403_proves_that_nothing_was_created() {
    let harness = Harness::with_request_timeout(Duration::from_millis(400)).await;
    let session = harness.session().await;
    let provisioner = provisioner(&harness);
    let refuse = |status, rpc_status| Fault::Refuse { status, rpc_status };

    for (status, rpc_status) in [
        (400, "INVALID_ARGUMENT"),
        (400, "FAILED_PRECONDITION"),
        (403, "PERMISSION_DENIED"),
        (403, "RESOURCE_EXHAUSTED"),
    ] {
        harness
            .sim
            .inject_once(Route::CreateRuntime, refuse(status, rpc_status));
        assert_eq!(
            provisioner
                .create_runtime(&session, &create_request())
                .await,
            Ok(CreateOutcome::DefiniteNonCreatingRefusal {
                status,
                reason: rpc_status.into(),
            })
        );
    }

    harness
        .sim
        .inject_once(Route::CreateRuntime, refuse(409, "ALREADY_EXISTS"));
    assert_eq!(
        provisioner
            .create_runtime(&session, &create_request())
            .await,
        Ok(CreateOutcome::AlreadyExists)
    );

    let reply = |status, body: &str| Fault::Reply {
        status,
        body: body.into(),
    };
    let ambiguous = [
        ("408", refuse(408, "DEADLINE_EXCEEDED")),
        (
            "429 with a listed status",
            refuse(429, "RESOURCE_EXHAUSTED"),
        ),
        ("500", refuse(500, "INTERNAL")),
        (
            "503 with a listed status",
            refuse(503, "FAILED_PRECONDITION"),
        ),
        ("401", refuse(401, "UNAUTHENTICATED")),
        ("404", refuse(404, "NOT_FOUND")),
        ("403 with an unlisted status", refuse(403, "ABORTED")),
        ("400 without JSON", reply(400, "bad request")),
        ("200 without JSON", reply(200, "<html>")),
        ("200 without a name", reply(200, "{}")),
        ("redirect", reply(307, "")),
        ("oversized", reply(200, &" ".repeat((1 << 20) + 1))),
        ("connection reset", Fault::Disconnect),
        ("timeout", Fault::Delay(Duration::from_secs(2))),
    ];
    for (label, fault) in ambiguous {
        harness.sim.inject_once(Route::CreateRuntime, fault);
        let outcome = provisioner
            .create_runtime(&session, &create_request())
            .await
            .unwrap();
        assert!(
            matches!(outcome, CreateOutcome::Ambiguous { .. }),
            "{label}: {outcome:?}"
        );
    }
}

#[tokio::test]
async fn invalid_input_is_an_error_and_nothing_is_sent() {
    let harness = Harness::start().await;
    let session = harness.session().await;
    let provisioner = provisioner(&harness);
    let good = create_request();

    let mut bad_id = good.clone();
    bad_id.runtime_id = "uc-NOT-HEX".into();
    let mut not_v4 = good.clone();
    not_v4.request_id = Uuid::from_u128(7);
    let mut no_shape = good.clone();
    no_shape.spec.shape.clear();
    let mut empty_version = good.clone();
    empty_version.version.clear();
    let mut spaced_version = good.clone();
    spaced_version.version = "2026.10 ".into();
    let mut slash_version = good.clone();
    slash_version.version = "../2026.10".into();
    let mut long_version = good.clone();
    long_version.version = "a".repeat(65);
    for request in [
        bad_id,
        not_v4,
        no_shape,
        empty_version,
        spaced_version,
        slash_version,
        long_version,
    ] {
        let result: Result<_, ProviderError> = provisioner.create_runtime(&session, &request).await;
        assert!(
            matches!(result, Err(ProviderError::InvalidArgument(_))),
            "{request:?}: {result:?}"
        );
    }

    let mut profile = harness.profile();
    profile.quota_project = None;
    let no_project = harness.sessions.session(&profile).await.unwrap();
    let request: CreateRequest = create_request();
    assert_eq!(
        provisioner.create_runtime(&no_project, &request).await,
        Err(ProviderError::QuotaProjectMissing)
    );

    assert!(harness.sim.requests_for(Route::CreateRuntime).is_empty());
}

#[tokio::test]
async fn operations_report_failure_and_use_wait_as_a_fallback() {
    let harness = Harness::start().await;
    let session = harness.session().await;
    let provisioner = provisioner(&harness);
    let outcome = provisioner
        .create_runtime(&session, &create_request())
        .await
        .unwrap();
    let CreateOutcome::OperationStarted { operation_name, .. } = outcome else {
        panic!("{outcome:?}");
    };
    harness
        .sim
        .finish_operation(&operation_name, Some((8, "no capacity")));
    let failed = OperationState::Failed { code: 8 };

    harness.sim.inject_once(
        Route::GetOperation,
        Fault::Refuse {
            status: 405,
            rpc_status: "UNIMPLEMENTED",
        },
    );
    assert_eq!(
        provisioner.poll_operation(&session, &operation_name).await,
        Ok(failed.clone())
    );
    assert_eq!(harness.sim.requests_for(Route::WaitOperation).len(), 1);

    assert_eq!(
        provisioner
            .wait_operation(&session, &operation_name, Duration::from_secs(600))
            .await,
        Ok(failed)
    );
    let wait = &harness.sim.requests_for(Route::WaitOperation)[1];
    assert_eq!(wait.method, "POST");
    assert!(wait.path.ends_with(":wait"));
    // The server hold time stays below the request limit.
    assert_eq!(wait.body, r#"{"timeout":"6.000s"}"#);

    let missing = provisioner
        .poll_operation(&session, "operations/unknown")
        .await;
    assert_eq!(
        missing,
        Err(ProviderError::Status {
            status: 404,
            rpc_status: Some("NOT_FOUND".into())
        })
    );
    assert_eq!(
        provisioner
            .poll_operation(&session, "operations/../secret")
            .await,
        Err(ProviderError::InvalidArgument("operation name"))
    );
}
