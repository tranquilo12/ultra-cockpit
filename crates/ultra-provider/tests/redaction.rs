//! No secret appears in `Debug` output, in an error or in a log at `TRACE` level.
//!
//! This file has its own process, so it can install a global subscriber.

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};

use common::Harness;
use ultra_provider::simulator::{
    ACCESS_TOKEN_PREFIX, CLIENT_SECRET, Fault, PROXY_TOKEN, REFRESH_TOKEN, Route,
};
use ultra_provider::{
    Attacher, CalibrationExecutor, ColabAttacher, ColabObserver, SecretProxyToken, SecretToken,
    canonical_c1_diagnostic_sha256,
};

const SECRETS: [&str; 4] = [
    ACCESS_TOKEN_PREFIX,
    CLIENT_SECRET,
    REFRESH_TOKEN,
    PROXY_TOKEN,
];

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn assert_clean(label: &str, text: &str) {
    for secret in SECRETS {
        if let Some(line) = text.lines().find(|line| line.contains(secret)) {
            panic!("{label} shows {secret}: {line}");
        }
    }
}

#[tokio::test]
async fn secrets_stay_out_of_debug_output_and_trace_logs() {
    let capture = Capture::default();
    let writer = capture.clone();
    // `try_init` also forwards the records of the `log` crate, which `tungstenite` uses.
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .try_init()
        .unwrap();

    assert_eq!(format!("{:?}", SecretToken::new("value")), "[REDACTED]");
    assert_eq!(
        format!("{:?}", SecretProxyToken::new("value")),
        "[REDACTED]"
    );

    let harness = Harness::start().await;
    harness.sim.add_runtime("uc-redaction", "VARIANT_GPU", "L4");
    let session = harness.session().await;
    let attacher = ColabAttacher::new(harness.config.clone()).unwrap();
    let observer = ColabObserver::new(harness.config.clone()).unwrap();
    let check = observer.check_account(&session).await.unwrap();
    let connection = attacher
        .fetch_connection_info(&session, "runtimes/uc-redaction")
        .await
        .unwrap();
    let jupyter = attacher.jupyter(&connection).unwrap();
    let report = CalibrationExecutor::new(&attacher)
        .run(
            &session,
            "runtimes/uc-redaction",
            &canonical_c1_diagnostic_sha256(),
        )
        .await
        .unwrap();

    tracing::info!(?session, ?connection, ?jupyter, "values in a log field");
    let debug = format!(
        "{session:?}\n{connection:?}\n{jupyter:?}\n{check:?}\n{report:?}\n{:?}",
        harness.config
    );
    assert_clean("Debug", &debug);
    assert!(debug.contains("[REDACTED]"));

    // Errors on the paths that hold a secret.
    harness.sim.set_proxy_token_expired(true);
    let upgrade = jupyter
        .execute("kernel-9", "1", std::time::Duration::from_secs(2))
        .await
        .unwrap_err();
    harness.sim.inject_once(Route::Token, Fault::Disconnect);
    harness.sessions.invalidate("primary").await;
    let refresh = harness
        .sessions
        .session(&harness.profile())
        .await
        .unwrap_err();
    assert_clean(
        "errors",
        &format!("{upgrade:?} {upgrade} {refresh:?} {refresh}"),
    );

    let log = String::from_utf8_lossy(&capture.0.lock().unwrap()).into_owned();
    assert_clean("the log", &log);
    // The capture works, and it includes records from the WebSocket library.
    assert!(log.contains("values in a log field"));
    assert!(
        log.contains("tungstenite"),
        "no WebSocket records were captured"
    );
}
