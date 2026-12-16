//! Credential sources, single-flight caching and the account binding.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{ACCOUNT, Harness, SERVICE, ScratchDir};
use futures_util::future::join_all;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ultra_provider::simulator::{self, Fault, QUOTA_PROJECT, Route};
use ultra_provider::{
    AuthError, AuthKind, AuthSource, ColabObserver, Observer, ProfileAuth, ProviderError,
};

fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

fn adc_profile(path: std::path::PathBuf) -> ProfileAuth {
    ProfileAuth {
        profile_id: "adc".into(),
        source: AuthSource::AdcFile { path },
        quota_project: None,
        expected_subject_id: None,
    }
}

#[tokio::test]
async fn one_refresh_serves_all_concurrent_callers() {
    let harness = Harness::start().await;
    harness
        .sim
        .inject(Route::Token, Fault::Delay(Duration::from_millis(150)));
    let profile = harness.profile();

    let sessions = join_all((0..16).map(|_| harness.sessions.session(&profile))).await;

    let first = sessions[0].as_ref().unwrap();
    for session in &sessions {
        assert!(Arc::ptr_eq(first, session.as_ref().unwrap()));
    }
    assert_eq!(harness.sim.requests_for(Route::Token).len(), 1);
    assert_eq!(harness.sim.requests_for(Route::UserInfo).len(), 1);
    assert_eq!(harness.keychain.read_count(), 1);
    assert_eq!(first.verified_subject_id(), sha256_hex("sim-subject-alpha"));
    assert_eq!(first.auth_kind(), AuthKind::OauthKeychain);
    assert_eq!(first.quota_project(), Some(QUOTA_PROJECT));
}

#[tokio::test]
async fn concurrent_callers_share_one_failure() {
    let harness = Harness::with_request_timeout(Duration::from_millis(300)).await;
    harness
        .sim
        .inject(Route::Token, Fault::Delay(Duration::from_secs(2)));
    let profile = harness.profile();

    let results = join_all((0..8).map(|_| harness.sessions.session(&profile))).await;

    for result in results {
        assert_eq!(
            result.unwrap_err(),
            AuthError::RefreshUnavailable(ProviderError::Timeout)
        );
    }
    assert_eq!(harness.sim.requests_for(Route::Token).len(), 1);
}

#[tokio::test]
async fn a_token_that_is_close_to_expiry_is_replaced_early() {
    let harness = Harness::start().await;
    harness.sim.set_token_lifetime_s(100);
    harness.session().await;
    harness.session().await;
    assert_eq!(harness.sim.requests_for(Route::Token).len(), 2);

    harness.sim.set_token_lifetime_s(3600);
    harness.session().await;
    harness.session().await;
    assert_eq!(harness.sim.requests_for(Route::Token).len(), 3);
}

#[tokio::test]
async fn a_verified_token_with_time_left_covers_a_refresh_outage() {
    let harness = Harness::start().await;
    harness.sim.set_token_lifetime_s(100);
    let first = harness.session().await;
    harness.sim.inject(Route::Token, Fault::Unavailable);

    let during_outage = harness.session().await;
    assert!(Arc::ptr_eq(&first, &during_outage));

    // A rejected token is never a fallback.
    harness.sessions.invalidate("primary").await;
    let error = harness
        .sessions
        .session(&harness.profile())
        .await
        .unwrap_err();
    assert!(error.is_transient(), "{error:?}");
}

#[tokio::test]
async fn a_changed_account_is_refused_until_the_profile_is_forgotten() {
    let harness = Harness::start().await;
    let alpha = harness.session().await;
    harness.sim.set_subject("sim-subject-beta");
    harness.sessions.invalidate("primary").await;

    // The binding survives `invalidate` and repeated attempts.
    for _ in 0..2 {
        assert_eq!(
            harness
                .sessions
                .session(&harness.profile())
                .await
                .unwrap_err(),
            AuthError::SubjectMismatch
        );
    }

    harness.sessions.forget("primary");
    let beta = harness.session().await;
    assert_ne!(alpha.verified_subject_id(), beta.verified_subject_id());
}

#[tokio::test]
async fn an_account_swap_at_an_early_refresh_is_refused() {
    let harness = Harness::start().await;
    harness.sim.set_token_lifetime_s(100);
    harness.session().await;
    // Nothing tells the manager. The stored credential now answers for another account.
    harness.sim.set_subject("sim-subject-beta");

    // The old token still has time, and it must not cover the mismatch.
    for _ in 0..2 {
        assert_eq!(
            harness
                .sessions
                .session(&harness.profile())
                .await
                .unwrap_err(),
            AuthError::SubjectMismatch
        );
    }
}

#[tokio::test]
async fn a_recorded_subject_binds_the_first_use_and_a_cached_session() {
    let harness = Harness::start().await;
    let mut profile = harness.profile();
    profile.expected_subject_id = Some(sha256_hex("sim-subject-other"));
    assert_eq!(
        harness.sessions.session(&profile).await.unwrap_err(),
        AuthError::SubjectMismatch
    );

    profile.expected_subject_id = Some(sha256_hex("sim-subject-alpha"));
    harness.sessions.session(&profile).await.unwrap();

    profile.expected_subject_id = Some(sha256_hex("sim-subject-other"));
    assert_eq!(
        harness.sessions.session(&profile).await.unwrap_err(),
        AuthError::SubjectMismatch
    );
}

#[tokio::test]
async fn a_live_stored_token_is_used_until_the_provider_rejects_it() {
    let harness = Harness::start().await;
    let mut stored: Value = serde_json::from_str(&simulator::oauth_credential_json()).unwrap();
    stored["token"] = json!(harness.sim.issue_access_token());
    stored["expiry"] = json!("2099-01-01T00:00:00.123456Z");
    harness
        .keychain
        .insert(SERVICE, ACCOUNT, stored.to_string());

    harness.session().await;
    assert!(harness.sim.requests_for(Route::Token).is_empty());
    assert_eq!(harness.sim.requests_for(Route::UserInfo).len(), 1);

    // After a 401 the stored token is not tried again.
    harness.sessions.invalidate("primary").await;
    harness.session().await;
    assert_eq!(harness.sim.requests_for(Route::Token).len(), 1);
    assert_eq!(harness.sim.requests_for(Route::UserInfo).len(), 2);

    // A new process finds the stored token revoked and refreshes.
    harness.sim.revoke_access_tokens();
    harness.sessions.forget("primary");
    harness.session().await;
    assert_eq!(harness.sim.requests_for(Route::Token).len(), 2);
}

#[tokio::test]
async fn an_adc_file_supplies_the_project_for_public_calls_only() {
    let harness = Harness::start().await;
    let scratch = ScratchDir::new("adc");
    let path = scratch.path().join("application_default_credentials.json");
    std::fs::write(&path, simulator::adc_credential_json()).unwrap();

    let session = harness
        .sessions
        .session(&adc_profile(path.clone()))
        .await
        .unwrap();
    assert_eq!(session.auth_kind(), AuthKind::AdcFile);
    assert_eq!(session.quota_project(), Some(QUOTA_PROJECT));

    let observer = ColabObserver::new(harness.config.clone()).unwrap();
    observer.usage(&session).await.unwrap();
    observer.subscription(&session).await.unwrap();
    for request in harness.sim.requests() {
        let public = request.route == Some(Route::Subscription);
        assert_eq!(
            request.header("x-goog-user-project").is_some(),
            public,
            "{:?}",
            request.route
        );
        assert!(!request.body.contains("quota_project"));
    }

    let mut overridden = adc_profile(path.clone());
    overridden.quota_project = Some("other-project".into());
    let session = harness.sessions.session(&overridden).await.unwrap();
    assert_eq!(session.quota_project(), Some("other-project"));
}

#[tokio::test]
async fn adc_files_of_another_type_or_no_file_are_refused() {
    let harness = Harness::start().await;
    let scratch = ScratchDir::new("adc-bad");
    let path = scratch.path().join("service_account.json");
    std::fs::write(&path, r#"{"type":"service_account"}"#).unwrap();

    assert_eq!(
        harness
            .sessions
            .session(&adc_profile(path))
            .await
            .unwrap_err(),
        AuthError::UnsupportedCredentialType
    );
    assert_eq!(
        harness
            .sessions
            .session(&adc_profile(scratch.path().join("absent.json")))
            .await
            .unwrap_err(),
        AuthError::CredentialsMissing
    );
    assert!(harness.sim.requests().is_empty());
}

#[tokio::test]
async fn credential_failures_keep_their_meaning_and_send_nothing() {
    let harness = Harness::start().await;
    let expect = |error: AuthError| {
        let harness = &harness;
        async move {
            harness.sessions.forget("primary");
            assert_eq!(
                harness
                    .sessions
                    .session(&harness.profile())
                    .await
                    .unwrap_err(),
                error
            );
        }
    };

    harness
        .keychain
        .fail_with(Some(AuthError::KeychainInteractionNotAllowed));
    expect(AuthError::KeychainInteractionNotAllowed).await;
    harness.keychain.fail_with(None);

    harness.keychain.insert(SERVICE, ACCOUNT, "not json");
    expect(AuthError::MalformedCredentials("not JSON")).await;

    harness.keychain.insert(SERVICE, ACCOUNT, "{}");
    expect(AuthError::MalformedCredentials("client_id")).await;
    assert!(harness.sim.requests().is_empty());

    let mut revoked: Value = serde_json::from_str(&simulator::oauth_credential_json()).unwrap();
    revoked["refresh_token"] = json!("sim-refresh-token-revoked");
    harness
        .keychain
        .insert(SERVICE, ACCOUNT, revoked.to_string());
    expect(AuthError::RefreshRejected {
        code: "invalid_grant".into(),
    })
    .await;
    assert!(harness.sim.requests_for(Route::UserInfo).is_empty());
}

#[tokio::test]
async fn a_token_whose_account_cannot_be_checked_is_not_cached() {
    let harness = Harness::start().await;
    harness.sim.inject_once(Route::UserInfo, Fault::Unavailable);

    let error = harness
        .sessions
        .session(&harness.profile())
        .await
        .unwrap_err();
    assert!(
        matches!(error, AuthError::IdentityUnavailable(_)),
        "{error:?}"
    );

    harness.session().await;
    assert_eq!(harness.sim.requests_for(Route::Token).len(), 2);
}

/// Reads only a name that cannot exist, so no user item is touched.
#[cfg(target_os = "macos")]
#[test]
fn a_missing_keychain_item_is_credentials_missing_without_a_prompt() {
    use ultra_provider::{KeychainReader, MacOsKeychainReader};

    let name = "ultra-cockpit.nonexistent.test";
    let result = MacOsKeychainReader.read_generic_password(name, name);

    assert_eq!(result.unwrap_err(), AuthError::CredentialsMissing);
}
