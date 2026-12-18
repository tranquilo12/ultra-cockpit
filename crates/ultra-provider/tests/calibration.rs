//! Calibration C1 end to end over the fake Jupyter server, and the diagnostic script itself.

mod common;

use std::process::Command;
use std::time::Duration;

use common::Harness;
use sha2::{Digest, Sha256};
use ultra_provider::simulator::{Fault, G4_FAIL_REPORT, KernelScript, PROXY_TOKEN, Route};
use ultra_provider::{
    Attacher, CANONICAL_C1_DIAGNOSTIC_SCRIPT, CalibrationError, CalibrationExecutor, ColabAttacher,
    ConnectionInfo, ProviderError, ProxyCheckOutcome, SecretProxyToken,
    canonical_c1_diagnostic_sha256,
};

const NAME: &str = "runtimes/uc-calibration";

async fn setup() -> (Harness, ColabAttacher) {
    let harness = Harness::start().await;
    harness
        .sim
        .add_runtime("uc-calibration", "VARIANT_GPU", "L4");
    let attacher = ColabAttacher::new(harness.config.clone()).unwrap();
    (harness, attacher)
}

#[tokio::test]
async fn a_different_hash_sends_nothing() {
    let (harness, attacher) = setup().await;
    let session = harness.session().await;
    let before = harness.sim.requests().len();

    let result = CalibrationExecutor::new(&attacher)
        .run(&session, NAME, &"0".repeat(64))
        .await;

    assert_eq!(result, Err(CalibrationError::DiagnosticHashMismatch));
    assert_eq!(harness.sim.requests().len(), before);
}

#[test]
fn the_hash_covers_the_exact_script_bytes() {
    assert_eq!(
        canonical_c1_diagnostic_sha256(),
        hex::encode(Sha256::digest(CANONICAL_C1_DIAGNOSTIC_SCRIPT))
    );
}

#[tokio::test]
async fn c1_runs_the_script_once_and_passes_g4_for_loopback_listeners() {
    let (harness, attacher) = setup().await;
    let session = harness.session().await;

    let report = CalibrationExecutor::new(&attacher)
        .run(&session, NAME, &canonical_c1_diagnostic_sha256())
        .await
        .unwrap();

    assert!(report.g4_passed);
    assert_eq!(report.gpu_name.as_deref(), Some("NVIDIA L4"));
    assert_eq!(report.vram_mb, Some(23_034));
    assert_eq!(report.ram_mb, Some(54_272));
    assert_eq!(report.runtime_version.as_deref(), Some("sim-image-1"));
    assert_eq!(report.tcp_listeners.len(), 2);
    assert_eq!(
        harness.sim.executed_code(),
        [CANONICAL_C1_DIAGNOSTIC_SCRIPT]
    );
    assert_eq!(harness.sim.open_kernels(), 0);

    for route in [
        Route::CreateKernel,
        Route::KernelChannels,
        Route::DeleteKernel,
    ] {
        let requests = harness.sim.requests_for(route);
        assert_eq!(requests.len(), 1, "{route:?}");
        let request = &requests[0];
        assert_eq!(request.header("origin"), None, "{route:?}");
        assert_eq!(request.header("authorization"), None, "{route:?}");
        assert_eq!(request.header("x-goog-user-project"), None, "{route:?}");
        assert_eq!(
            request.header("x-colab-client-agent"),
            Some("ultra-cockpit")
        );
    }
    let upgrade = &harness.sim.requests_for(Route::KernelChannels)[0];
    let query_pairs: Vec<(String, String)> =
        reqwest::Url::parse(&format!("https://example.invalid/?{}", upgrade.query))
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
    assert_eq!(query_pairs.len(), 2, "query={}", upgrade.query);
    let session_pair = query_pairs
        .iter()
        .find(|(k, _)| k == "session_id")
        .expect("missing session_id");
    assert_eq!(session_pair.1.len(), 32);
    assert!(session_pair.1.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(
        query_pairs
            .iter()
            .any(|(k, v)| k == "token" && v == PROXY_TOKEN)
    );
    assert!(!query_pairs.iter().any(|(k, _)| k == "colab-runtime-proxy-token"));
    assert_eq!(
        upgrade.header("x-colab-runtime-proxy-token"),
        Some(PROXY_TOKEN)
    );
    let create = &harness.sim.requests_for(Route::CreateKernel)[0];
    assert_eq!(
        create.header("x-colab-runtime-proxy-token"),
        Some(PROXY_TOKEN)
    );
    // The full resource, which holds the token, is read without a field mask.
    assert_eq!(harness.sim.requests_for(Route::GetRuntime)[0].query, "");
}

#[tokio::test]
async fn c1_fails_g4_when_another_host_can_reach_a_listener() {
    let (harness, attacher) = setup().await;
    harness
        .sim
        .set_kernel_script(KernelScript::Report(G4_FAIL_REPORT.into()));
    let session = harness.session().await;

    let report = CalibrationExecutor::new(&attacher)
        .run(&session, NAME, &canonical_c1_diagnostic_sha256())
        .await
        .unwrap();

    assert!(!report.g4_passed);
    assert!(
        report
            .tcp_listeners
            .iter()
            .any(|l| l.local_addr == "0.0.0.0" && l.port == 22)
    );
    assert_eq!(harness.sim.open_kernels(), 0);
}

#[tokio::test]
async fn the_kernel_is_deleted_after_each_kind_of_failure() {
    let (harness, attacher) = setup().await;
    let session = harness.session().await;
    let executor = CalibrationExecutor::new(&attacher).with_timeout(Duration::from_millis(400));
    let kernel_error =
        |ename: &'static str| CalibrationError::Provider(ProviderError::Kernel { ename });

    let cases = [
        (KernelScript::Raise("OSError"), kernel_error("OSError")),
        (KernelScript::Restart, kernel_error("a kernel restart")),
        (
            KernelScript::Hang,
            CalibrationError::Provider(ProviderError::Timeout),
        ),
        (
            KernelScript::Disconnect,
            CalibrationError::Provider(ProviderError::WebSocket),
        ),
        (
            KernelScript::Report("not a report".into()),
            CalibrationError::MalformedReport,
        ),
    ];
    for (index, (script, expected)) in cases.into_iter().enumerate() {
        harness.sim.set_kernel_script(script);
        let result = executor
            .run(&session, NAME, &canonical_c1_diagnostic_sha256())
            .await;
        assert_eq!(result, Err(expected));
        assert_eq!(harness.sim.open_kernels(), 0);
        assert_eq!(
            harness.sim.requests_for(Route::DeleteKernel).len(),
            index + 1
        );
    }
}

#[tokio::test]
async fn a_kernel_that_stays_is_an_error_that_keeps_the_report() {
    let (harness, attacher) = setup().await;
    let session = harness.session().await;
    harness.sim.inject(Route::DeleteKernel, Fault::Unavailable);

    let result = CalibrationExecutor::new(&attacher)
        .run(&session, NAME, &canonical_c1_diagnostic_sha256())
        .await;

    let Err(CalibrationError::KernelCleanup { report, source }) = result else {
        panic!("{result:?}");
    };
    assert!(report.g4_passed);
    assert!(source.is_retryable());
    assert_eq!(harness.sim.requests_for(Route::DeleteKernel).len(), 2);
}

#[tokio::test]
async fn an_expired_proxy_token_is_unauthorized() {
    let (harness, attacher) = setup().await;
    harness.sim.set_proxy_token_expired(true);
    let session = harness.session().await;

    let result = CalibrationExecutor::new(&attacher)
        .run(&session, NAME, &canonical_c1_diagnostic_sha256())
        .await;

    assert_eq!(
        result,
        Err(CalibrationError::Provider(ProviderError::Unauthorized))
    );
    assert_eq!(harness.sim.open_kernels(), 0);
}

#[tokio::test]
async fn a_proxy_url_that_would_expose_the_token_is_refused() {
    let (harness, attacher) = setup().await;
    let session = harness.session().await;

    for url in [
        "http://runtime.example.invalid",
        "https://user:password@runtime.example.invalid",
        "file:///tmp/socket",
    ] {
        let body = serde_json::json!({
            "name": NAME,
            "connectionInfo": {
                "url": url, "token": PROXY_TOKEN, "expireTime": "2099-01-01T00:00:00Z"
            }
        });
        harness.sim.inject_once(
            Route::GetRuntime,
            Fault::Reply {
                status: 200,
                body: body.to_string(),
            },
        );
        let result = CalibrationExecutor::new(&attacher)
            .run(&session, NAME, &canonical_c1_diagnostic_sha256())
            .await;
        assert!(
            matches!(
                result,
                Err(CalibrationError::Provider(ProviderError::InvalidArgument(
                    _
                )))
            ),
            "{url}: {result:?}"
        );
    }
    assert!(harness.sim.requests_for(Route::CreateKernel).is_empty());
}

/// Every other test uses `ws://`. This one proves that the TLS setup of `wss://` works:
/// without exactly one crypto provider, `rustls` panics here.
#[tokio::test]
async fn a_secure_proxy_url_builds_tls_and_fails_cleanly() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            drop(stream);
        }
    });
    let (harness, attacher) = setup().await;
    let connection = ConnectionInfo {
        url: format!("https://127.0.0.1:{port}"),
        token: SecretProxyToken::new("synthetic"),
        expire_time: String::new(),
        expire_wall_s: i64::MAX,
        endpoint: None,
        runtime_version: None,
    };
    let jupyter = attacher.jupyter(&connection).unwrap();

    let socket = jupyter
        .execute("kernel-1", "1", Duration::from_secs(5))
        .await;
    assert_eq!(socket, Err(ProviderError::WebSocket));
    let http = jupyter.create_kernel().await.unwrap_err();
    assert!(http.is_retryable(), "{http:?}");

    server.abort();
    drop(harness);
}

/// Run the real script with synthetic `/proc` tables and a synthetic `nvidia-smi`.
#[test]
fn the_diagnostic_decodes_the_socket_tables() {
    const WRAPPER: &str = r#"
import pathlib, subprocess, sys, types

script, case = sys.argv[1], sys.argv[2]
head = "  sl  local_address rem_address   st\n"
tables = {
    "/proc/meminfo": "MemTotal:       55574528 kB\nMemFree: 1 kB\n",
    "/proc/net/tcp": head
    + "   0: 0100007F:1F90 00000000:0000 0A 00000000\n"
    + "   1: 00000000:0016 00000000:0000 0A 00000000\n"
    + "   2: 0100007F:C350 0100007F:1F90 01 00000000\n",
    "/proc/net/tcp6": head
    + "   0: 00000000000000000000000001000000:0BB8 00000000000000000000000000000000:0000 0A\n"
    + "   1: 0000000000000000FFFF00000100007F:0BB9 00000000000000000000000000000000:0000 0A\n",
}
if case == "no-tcp-table":
    del tables["/proc/net/tcp"]
if case == "no-ipv6":
    del tables["/proc/net/tcp6"]

def read_text(self, *args, **kwargs):
    if str(self) not in tables:
        raise FileNotFoundError(str(self))
    return tables[str(self)]

def run(args, **kwargs):
    if case == "no-gpu":
        raise FileNotFoundError(args[0])
    return types.SimpleNamespace(stdout="NVIDIA L4, 23034\n")

pathlib.Path.read_text = read_text
subprocess.run = run
exec(compile(script, "c1_diagnostic", "exec"), {"__name__": "__main__"})
"#;

    let run = |case: &str| -> Option<serde_json::Value> {
        let output = match Command::new("python3")
            .args([
                "-I",
                "-B",
                "-c",
                WRAPPER,
                CANONICAL_C1_DIAGNOSTIC_SCRIPT,
                case,
            ])
            .output()
        {
            Ok(output) => output,
            Err(error) => {
                println!("SKIPPED: python3 is not available: {error}");
                return None;
            }
        };
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(stdout.lines().count(), 1, "{stdout}");
        Some(serde_json::from_str(&stdout).unwrap())
    };

    let Some(full) = run("full") else { return };
    let listener = |proto: &str, addr: &str, port: u16, loopback: bool| {
        serde_json::json!({
            "proto": proto, "local_addr": addr, "port": port, "is_loopback": loopback
        })
    };
    assert_eq!(full["gpu_name"], "NVIDIA L4");
    assert_eq!(full["vram_mb"], 23_034);
    assert_eq!(full["ram_mb"], 54_272);
    assert_eq!(
        full["tcp_listeners"],
        serde_json::json!([
            listener("tcp", "127.0.0.1", 8080, true),
            listener("tcp", "0.0.0.0", 22, false),
            listener("tcp6", "::1", 3000, true),
            listener("tcp6", "::ffff:127.0.0.1", 3001, true),
        ])
    );

    let no_gpu = run("no-gpu").unwrap();
    assert!(no_gpu["gpu_name"].is_null() && no_gpu["vram_mb"].is_null());
    assert_eq!(
        run("no-ipv6").unwrap()["tcp_listeners"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    assert!(run("no-tcp-table").unwrap()["tcp_listeners"].is_null());
}

#[tokio::test]
async fn check_ready_classifies_warmup_errors_and_fatal_failures() {
    let (harness, attacher) = setup().await;
    let session = harness.session().await;
    let executor = CalibrationExecutor::new(&attacher);

    let outcome = executor.check_ready(&session, NAME).await.unwrap();
    let ProxyCheckOutcome::Ready(connection) = outcome else {
        panic!("expected Ready");
    };
    assert_eq!(harness.sim.requests_for(Route::ListKernels).len(), 1);
    assert!(harness.sim.requests_for(Route::CreateKernel).is_empty());

    assert_eq!(
        executor.run_with_connection(&connection, &"0".repeat(64)).await,
        Err(CalibrationError::DiagnosticHashMismatch)
    );
    assert!(harness.sim.requests_for(Route::CreateKernel).is_empty());

    for fault in [
        Fault::Unavailable,
        Fault::Reply {
            status: 404,
            body: String::new(),
        },
        Fault::Disconnect,
    ] {
        harness.sim.inject_once(Route::ListKernels, fault);
        let outcome = executor.check_ready(&session, NAME).await.unwrap();
        assert!(
            matches!(outcome, ProxyCheckOutcome::WarmingUp(_)),
            "expected WarmingUp"
        );
    }

    harness.sim.set_proxy_token_expired(true);
    assert_eq!(
        executor.check_ready(&session, NAME).await.unwrap_err(),
        ProviderError::Unauthorized
    );
    harness.sim.set_proxy_token_expired(false);

    harness.sim.inject_once(
        Route::GetRuntime,
        Fault::Refuse {
            status: 404,
            rpc_status: "NOT_FOUND",
        },
    );
    assert_eq!(
        executor.check_ready(&session, NAME).await.unwrap_err(),
        ProviderError::Status {
            status: 404,
            rpc_status: Some("NOT_FOUND".into()),
        }
    );
}
