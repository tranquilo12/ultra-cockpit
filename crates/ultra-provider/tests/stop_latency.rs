//! Latency of one stop on warm loopback connections. It is alone in this file, so no other
//! test of the same process competes with it.

mod common;

use std::fs::File;
use std::io::Write;
use std::time::Instant;

use common::{Harness, ScratchDir};
use ultra_provider::simulator::Route;
use ultra_provider::{ColabTerminator, DeleteOutcome, Terminator};

const WARM_UP: usize = 3;
const ITERATIONS: usize = 40;
const FIRST_BYTES_LIMIT_MS: f64 = 50.0;

/// Nearest-rank percentile.
fn percentile(samples: &[f64], percent: usize) -> f64 {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted[(sorted.len() * percent).div_ceil(100).saturating_sub(1)]
}

fn milliseconds(from: Instant, to: Instant) -> f64 {
    to.duration_since(from).as_secs_f64() * 1_000.0
}

#[tokio::test]
async fn http_stop_dispatch_latency_breakdown() {
    let harness = Harness::start().await;
    let terminator = ColabTerminator::new(harness.config.clone()).unwrap();
    let session = harness.session().await;
    let scratch = ScratchDir::new("stop-latency");
    let (mut commit, mut first_bytes, mut response) = (Vec::new(), Vec::new(), Vec::new());

    for iteration in 0..WARM_UP + ITERATIONS {
        let id = format!("uc-latency-{iteration}");
        harness.sim.add_runtime(&id, "VARIANT_GPU", "L4");
        let name = format!("runtimes/{id}");

        // Stands for the ledger commit that must precede a stop.
        let commit_start = Instant::now();
        let mut file = File::create(scratch.path().join(&id)).unwrap();
        file.write_all(name.as_bytes()).unwrap();
        file.sync_data().unwrap();
        let commit_end = Instant::now();

        let dispatch = Instant::now();
        let outcome = terminator.delete_runtime(&session, &name).await.unwrap();
        let accepted = Instant::now();
        assert!(matches!(outcome, DeleteOutcome::Accepted { .. }));

        let received = harness
            .sim
            .requests_for(Route::DeleteRuntime)
            .last()
            .map(|r| r.received_at)
            .unwrap();
        if iteration >= WARM_UP {
            commit.push(milliseconds(commit_start, commit_end));
            first_bytes.push(milliseconds(dispatch, received));
            response.push(milliseconds(dispatch, accepted));
        }
    }

    println!("http_stop_dispatch_latency_breakdown: {ITERATIONS} warm loopback iterations");
    for (label, samples) in [
        ("durable_commit_ms", &commit),
        ("first_outbound_bytes_ms", &first_bytes),
        ("provider_response_ms", &response),
    ] {
        println!(
            "  {label:<24} p50 {:>8.3}  p95 {:>8.3}",
            percentile(samples, 50),
            percentile(samples, 95)
        );
    }
    let p95 = percentile(&first_bytes, 95);
    assert!(
        p95 < FIRST_BYTES_LIMIT_MS,
        "first outbound bytes p95 {p95:.3} ms"
    );
}
