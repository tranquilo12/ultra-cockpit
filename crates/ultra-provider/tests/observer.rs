//! Read paths: surfaces, headers, pagination completeness and failure modes.

mod common;

use std::time::Duration;

use common::Harness;
use ultra_domain::MilliCu;
use ultra_provider::simulator::{Fault, QUOTA_PROJECT, Route};
use ultra_provider::{ColabObserver, Observer, ProviderError};

const PUBLIC_ROUTES: [Route; 3] = [
    Route::Subscription,
    Route::RuntimeSpecs,
    Route::ListRuntimes,
];
const PRIVATE_ROUTES: [Route; 3] = [Route::Token, Route::UserInfo, Route::CcuInfo];

fn observer(harness: &Harness) -> ColabObserver {
    ColabObserver::new(harness.config.clone()).unwrap()
}

#[tokio::test]
async fn account_reads_go_to_their_own_surfaces_with_the_right_headers() {
    let harness = Harness::start().await;
    harness.sim.set_usage(742.5019, 12.8811, 1);
    let session = harness.session().await;

    let check = observer(&harness).check_account(&session).await.unwrap();

    assert_eq!(check.verified_subject_id, session.verified_subject_id());
    let usage = check.usage.unwrap();
    assert_eq!(usage.balance_mcu, MilliCu(742_501));
    assert_eq!(usage.rate_mcu_h, MilliCu(12_882));
    assert_eq!(usage.assignments_count, 1);
    assert_eq!(check.subscription.unwrap().display_tier, "PRO_PLUS");
    let specs = check.runtime_specs.unwrap();
    assert_eq!(specs.len(), 4);
    assert_eq!(specs.iter().filter(|s| s.eligible).count(), 2);
    // ProtoJSON `{}` is a complete, empty inventory.
    assert_eq!(check.runtime_inventory, Ok(Vec::new()));

    for route in PUBLIC_ROUTES {
        for request in harness.sim.requests_for(route) {
            assert_eq!(
                request.header("x-goog-user-project"),
                Some(QUOTA_PROJECT),
                "{route:?}"
            );
            if route == Route::ListRuntimes {
                assert!(
                    request
                        .query
                        .contains("fields=runtimes%28name%2CruntimeSpec%2Cversion%29"),
                    "{}",
                    request.query
                );
                assert!(!request.query.contains("nextPageToken"));
                assert!(!request.query.contains("connectionInfo"));
            }
        }
        assert!(!harness.sim.requests_for(route).is_empty(), "{route:?}");
    }
    for route in PRIVATE_ROUTES {
        for request in harness.sim.requests_for(route) {
            assert_eq!(request.header("x-goog-user-project"), None, "{route:?}");
        }
        assert!(!harness.sim.requests_for(route).is_empty(), "{route:?}");
    }
    let ccu = &harness.sim.requests_for(Route::CcuInfo)[0];
    assert_eq!(ccu.query, "authuser=0");
    assert_eq!(ccu.header("x-colab-client-agent"), Some("ultra-cockpit"));
}

#[tokio::test]
async fn inventory_follows_every_page_and_includes_runtimes_cockpit_did_not_create() {
    let harness = Harness::start().await;
    for index in 0..5 {
        harness
            .sim
            .add_runtime(&format!("external-{index}"), "VARIANT_GPU", "L4");
    }
    harness.sim.set_page_size(2);
    let session = harness.session().await;

    let inventory = observer(&harness)
        .runtime_inventory(&session)
        .await
        .unwrap();

    let names: Vec<_> = inventory.iter().map(|r| r.name.clone()).collect();
    assert_eq!(names, harness.sim.runtime_names());
    let requests = harness.sim.requests_for(Route::ListRuntimes);
    assert_eq!(requests.len(), 3);
    for request in &requests {
        // The field mask keeps the connection information out of an inventory read.
        assert!(
            request
                .query
                .contains("fields=runtimes%28name%2CruntimeSpec%2Cversion%29"),
            "{}",
            request.query
        );
        assert!(!request.query.contains("nextPageToken"));
        assert!(!request.query.contains("connectionInfo"));
    }
    assert!(requests[2].query.contains("pageToken=page-4"));
}

#[tokio::test]
async fn a_failed_or_unclear_page_makes_the_inventory_incomplete_and_never_empty() {
    let harness = Harness::start().await;
    for index in 0..5 {
        harness
            .sim
            .add_runtime(&format!("external-{index}"), "VARIANT_GPU", "L4");
    }
    harness.sim.set_page_size(2);
    let session = harness.session().await;
    let observer = observer(&harness);
    let reply = |body: &str| Fault::Reply {
        status: 200,
        body: body.into(),
    };

    let faults = [
        ("page 2 is unavailable", 1, Fault::Unavailable),
        ("page 2 disconnects", 1, Fault::Disconnect),
        (
            "page 1 holds an error",
            0,
            reply(r#"{"error":{"code":13}}"#),
        ),
        ("page 2 is not JSON", 1, reply("<html>")),
        ("a token repeats", 0, reply(r#"{"nextPageToken":"again"}"#)),
        ("a row has no name", 0, reply(r#"{"runtimes":[{}]}"#)),
    ];
    for (label, skip, fault) in faults {
        harness.sim.clear_faults();
        harness.sim.inject_after(Route::ListRuntimes, skip, fault);
        assert_eq!(observer.runtime_inventory(&session).await, None, "{label}");
    }
}

#[tokio::test]
async fn inventory_stops_at_the_page_limit() {
    let harness = Harness::start().await;
    for index in 0..32 {
        harness
            .sim
            .add_runtime(&format!("external-{index:02}"), "VARIANT_GPU", "L4");
    }
    harness.sim.set_page_size(1);
    let session = harness.session().await;
    let observer = observer(&harness);

    let at_limit = observer.runtime_inventory(&session).await;
    assert_eq!(at_limit.map(|list| list.len()), Some(32));

    harness.sim.add_runtime("external-99", "VARIANT_GPU", "L4");
    assert_eq!(observer.runtime_inventory(&session).await, None);
}

#[tokio::test]
async fn outages_timeouts_redirects_and_large_bodies_are_errors() {
    let harness = Harness::with_request_timeout(Duration::from_millis(400)).await;
    let session = harness.session().await;
    let observer = observer(&harness);

    harness.sim.inject_once(Route::CcuInfo, Fault::Unavailable);
    let error = observer.usage(&session).await.unwrap_err();
    assert_eq!(
        error,
        ProviderError::Status {
            status: 503,
            rpc_status: Some("UNAVAILABLE".into())
        }
    );
    assert!(error.is_retryable());

    harness
        .sim
        .inject_once(Route::CcuInfo, Fault::Delay(Duration::from_secs(2)));
    assert_eq!(observer.usage(&session).await, Err(ProviderError::Timeout));

    harness.sim.inject_once(Route::CcuInfo, Fault::Disconnect);
    assert_eq!(
        observer.usage(&session).await,
        Err(ProviderError::Transport)
    );

    let before = harness.sim.requests().len();
    harness.sim.inject_once(
        Route::Subscription,
        Fault::Reply {
            status: 302,
            body: String::new(),
        },
    );
    assert_eq!(
        observer.subscription(&session).await,
        Err(ProviderError::Status {
            status: 302,
            rpc_status: None
        })
    );
    assert_eq!(
        harness.sim.requests().len(),
        before + 1,
        "no redirect follows"
    );

    harness.sim.inject_once(
        Route::Subscription,
        Fault::Reply {
            status: 200,
            body: " ".repeat((1 << 20) + 1),
        },
    );
    assert_eq!(
        observer.subscription(&session).await,
        Err(ProviderError::BodyTooLarge)
    );
}

#[tokio::test]
async fn rate_drift_shows_on_the_next_read() {
    let harness = Harness::start().await;
    harness.sim.set_usage(500.0, 2.5, 1);
    harness.sim.set_rate_drift(0.25);
    let session = harness.session().await;
    let observer = observer(&harness);

    assert_eq!(
        observer.usage(&session).await.unwrap().rate_mcu_h,
        MilliCu(2_500)
    );
    assert_eq!(
        observer.usage(&session).await.unwrap().rate_mcu_h,
        MilliCu(2_750)
    );
}

#[tokio::test]
async fn a_revoked_token_is_unauthorized_until_the_session_is_invalidated() {
    let harness = Harness::start().await;
    let session = harness.session().await;
    let observer = observer(&harness);
    harness.sim.revoke_access_tokens();

    assert_eq!(
        observer.usage(&session).await,
        Err(ProviderError::Unauthorized)
    );

    harness.sessions.invalidate("primary").await;
    let renewed = harness.session().await;
    assert!(observer.usage(&renewed).await.is_ok());
}

#[tokio::test]
async fn check_account_refuses_a_token_that_answers_for_another_account() {
    let harness = Harness::start().await;
    let session = harness.session().await;
    harness.sim.inject(
        Route::UserInfo,
        Fault::Reply {
            status: 200,
            body: r#"{"sub":"sim-subject-intruder"}"#.into(),
        },
    );

    assert_eq!(
        observer(&harness).check_account(&session).await,
        Err(ProviderError::SubjectMismatch)
    );
    assert!(harness.sim.requests_for(Route::CcuInfo).is_empty());
}

#[tokio::test]
async fn a_public_read_without_a_quota_project_sends_nothing() {
    let harness = Harness::start().await;
    let mut profile = harness.profile();
    profile.quota_project = None;
    let session = harness.sessions.session(&profile).await.unwrap();
    let observer = observer(&harness);

    assert_eq!(
        observer.subscription(&session).await,
        Err(ProviderError::QuotaProjectMissing)
    );
    assert_eq!(observer.runtime_inventory(&session).await, None);
    let check = observer.check_account(&session).await.unwrap();
    assert_eq!(
        check.runtime_inventory,
        Err(ProviderError::QuotaProjectMissing)
    );
    assert!(harness.sim.requests_for(Route::Subscription).is_empty());
    assert!(harness.sim.requests_for(Route::ListRuntimes).is_empty());
    // Usage does not need a project.
    assert!(observer.usage(&session).await.is_ok());
}
