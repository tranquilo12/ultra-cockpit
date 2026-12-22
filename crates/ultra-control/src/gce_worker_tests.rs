use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use ultra_contract::{PROTOCOL_VERSION_V4, PublicIpcEnvelope, PublicIpcRequest};
use ultra_domain::{
    AdmissionPolicy, GceBuildSpec, GceCreateOutcome, GceLeaseState, GceProvisioningModel,
    MicroUsd, PHASE1_GCE_MACHINE_TYPE, Seconds, SleepPolicy,
};
use ultra_engine::{ClockSample, CockpitEngine, SystemClockSource};
use ultra_provider::{GceEndpointConfig, HttpGceClient, SecretToken};
use ultra_store::{GceAdmissionRequest, LedgerWriter, NewGceApproval};

use crate::gce_worker::{
    GceAuthTarget, GceOrchestrator, GceRuntimeAuth, GceStopWorker, GceWorkerExitGuard,
    SharedGceState, estimate_gce_cost_uusd, run_gce_orchestrator,
};
use crate::reaper::Reaper;
use crate::runtime::{DaemonHandle, RuntimeServices};

const SUBJ: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const SCRIPT: &[u8] = b"#!/usr/bin/env bash\necho redorca\n";

struct FixedClock(Mutex<ClockSample>);

impl FixedClock {
    fn new(wall_s: i64, monotonic_ns: u64) -> Self {
        Self(Mutex::new(ClockSample {
            boot_uuid: "test-boot".into(),
            uptime_ns: monotonic_ns,
            monotonic_ns,
            wall_s,
        }))
    }

    fn advance(&self, secs: i64) {
        let mut s = self.0.lock().unwrap();
        s.wall_s += secs;
        s.uptime_ns += (secs as u64) * 1_000_000_000;
        s.monotonic_ns += (secs as u64) * 1_000_000_000;
    }
}

impl SystemClockSource for FixedClock {
    fn sample(&self) -> ClockSample {
        self.0.lock().unwrap().clone()
    }
}

struct MockAuth {
    script: Vec<u8>,
}

impl GceRuntimeAuth for MockAuth {
    fn bearer_token(
        &self,
        target: &GceAuthTarget,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<SecretToken, String>> + Send + '_>,
    > {
        let ok = target.profile_id == "per" && target.verified_subject_id == SUBJ;
        Box::pin(async move {
            if ok {
                Ok(SecretToken::new("mock-tok"))
            } else {
                Err("auth target mismatch".into())
            }
        })
    }

    fn bootstrap_script(&self, expected_sha256: &str) -> Result<Vec<u8>, String> {
        let actual = hex::encode(Sha256::digest(&self.script));
        if actual != expected_sha256 {
            return Err("sha mismatch".into());
        }
        Ok(self.script.clone())
    }
}

#[derive(Default)]
struct MockGcp {
    insert_status: u16,
    instance_present: bool,
    instance_name: String,
    instance_labels: Value,
    op_pending: bool,
    op_get_override: Option<Value>,
    ops_status: u16,
    custom_ops: Option<Value>,
    last_request_id: String,
    insert_entered: Option<Arc<tokio::sync::Notify>>,
    insert_release: Option<Arc<tokio::sync::Notify>>,
    list_page2_name: Option<String>,
    list_always_contains: Option<String>,
    omit_instance_id: bool,
    manifest_json: Option<Value>,
    deletes: usize,
    inserts: usize,
}

async fn start_mock_gcp(st: Arc<Mutex<MockGcp>>) -> String {
    let app = Router::new()
        .route(
            "/compute/v1/projects/{project}/zones/{zone}/instances",
            post(
                |State(st): State<Arc<Mutex<MockGcp>>>,
                 Query(q): Query<std::collections::HashMap<String, String>>,
                 Json(body): Json<Value>| async move {
                    let (entered, release, insert_status, op_pending) = {
                        let mut s = st.lock().unwrap();
                        s.inserts += 1;
                        s.instance_name = body["name"].as_str().unwrap_or("").to_string();
                        s.instance_labels = body["labels"].clone();
                        s.last_request_id = q.get("requestId").cloned().unwrap_or_default();
                        (
                            s.insert_entered.clone(),
                            s.insert_release.clone(),
                            s.insert_status,
                            s.op_pending,
                        )
                    };
                    if let Some(n) = entered {
                        n.notify_one();
                    }
                    if let Some(r) = release {
                        r.notified().await;
                    }
                    match insert_status {
                        400 => (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error":{"errors":[{"reason":"QUOTA_EXCEEDED"}]}})),
                        ),
                        500 => (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"error":{}})),
                        ),
                        _ => {
                            if !op_pending {
                                st.lock().unwrap().instance_present = true;
                            }
                            (StatusCode::OK, Json(json!({"name":"op-1"})))
                        }
                    }
                },
            )
            .get(
                |State(st): State<Arc<Mutex<MockGcp>>>,
                 Query(q): Query<std::collections::HashMap<String, String>>| async move {
                    let s = st.lock().unwrap();
                    if let Some(ref p2) = s.list_page2_name {
                        return if q.get("pageToken").map(String::as_str) == Some("p2") {
                            (
                                StatusCode::OK,
                                Json(json!({"items":[{"name":p2,"id":"777","status":"RUNNING","labels":s.instance_labels}]})),
                            )
                        } else {
                            (StatusCode::OK, Json(json!({"items":[],"nextPageToken":"p2"})))
                        };
                    }
                    if let Some(ref forced) = s.list_always_contains {
                        return (
                            StatusCode::OK,
                            Json(json!({"items":[{"name":forced,"id":"777","status":"RUNNING","labels":s.instance_labels}]})),
                        );
                    }
                    if s.instance_present {
                        (
                            StatusCode::OK,
                            Json(json!({"items":[{"name":s.instance_name,"id":"777","status":"RUNNING","labels":s.instance_labels}]})),
                        )
                    } else {
                        (StatusCode::OK, Json(json!({"items":[]})))
                    }
                },
            ),
        )
        .route(
            "/compute/v1/projects/{project}/zones/{zone}/instances/{name}",
            get(
                |State(st): State<Arc<Mutex<MockGcp>>>,
                 Path((_, _, name)): Path<(String, String, String)>| async move {
                    let s = st.lock().unwrap();
                    if s.instance_present && s.instance_name == name {
                        let body = if s.omit_instance_id {
                            json!({"name":name,"status":"RUNNING","labels":s.instance_labels})
                        } else {
                            json!({"name":name,"id":"777","status":"RUNNING","labels":s.instance_labels})
                        };
                        (StatusCode::OK, Json(body))
                    } else {
                        (StatusCode::NOT_FOUND, Json(json!({})))
                    }
                },
            )
            .delete(|State(st): State<Arc<Mutex<MockGcp>>>| async move {
                let mut s = st.lock().unwrap();
                s.deletes += 1;
                if s.instance_present {
                    s.instance_present = false;
                    (StatusCode::OK, Json(json!({"name":"del-1"})))
                } else {
                    (StatusCode::NOT_FOUND, Json(json!({})))
                }
            }),
        )
        .route(
            "/compute/v1/projects/{project}/zones/{zone}/operations",
            get(|State(st): State<Arc<Mutex<MockGcp>>>| async move {
                let s = st.lock().unwrap();
                if s.ops_status == 500 {
                    return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":{}})));
                }
                if let Some(ref custom) = s.custom_ops {
                    return (StatusCode::OK, Json(custom.clone()));
                }
                if s.op_pending {
                    (
                        StatusCode::OK,
                        Json(json!({"items":[{"name":"op-1","clientOperationId":s.last_request_id,"status":"RUNNING","targetLink":format!(".../instances/{}", s.instance_name)}]})),
                    )
                } else {
                    (StatusCode::OK, Json(json!({"items":[]})))
                }
            }),
        )
        .route(
            "/compute/v1/projects/{project}/zones/{zone}/operations/{op}",
            get(
                |State(st): State<Arc<Mutex<MockGcp>>>,
                 Path((_, _, op)): Path<(String, String, String)>| async move {
                    let s = st.lock().unwrap();
                    if let Some(ref ov) = s.op_get_override {
                        return (StatusCode::OK, Json(ov.clone()));
                    }
                    if s.op_pending {
                        (StatusCode::OK, Json(json!({"name":op,"status":"RUNNING"})))
                    } else {
                        (StatusCode::OK, Json(json!({"name":op,"status":"DONE"})))
                    }
                },
            ),
        )
        .route(
            "/storage/v1/b/{bucket}/o/{object}",
            get(|State(st): State<Arc<Mutex<MockGcp>>>| async move {
                let s = st.lock().unwrap();
                if let Some(ref m) = s.manifest_json {
                    (StatusCode::OK, Json(m.clone()))
                } else {
                    (StatusCode::NOT_FOUND, Json(json!({})))
                }
            }),
        )
        .with_state(st);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn spawn_daemon(now_s: i64) -> (DaemonHandle, Arc<FixedClock>) {
    let writer = LedgerWriter::open_in_memory(now_s).unwrap();
    writer
        .raw_connection()
        .execute(
            "UPDATE accounts SET verified_subject_id = ?1 WHERE profile_id = 'per'",
            [SUBJ],
        )
        .unwrap();
    let engine = CockpitEngine::new(writer, AdmissionPolicy::default());
    let clock = Arc::new(FixedClock::new(now_s, 1_000_000_000));
    let daemon = DaemonHandle::spawn_runtime(
        engine,
        RuntimeServices {
            clock: clock.clone(),
            provider: None,
        },
        None,
    )
    .unwrap();
    daemon.mark_gce_workers_ready();
    (daemon, clock)
}

fn sample_spec() -> GceBuildSpec {
    GceBuildSpec {
        profile_id: "per".into(),
        owner_id: "RedOrca".into(),
        project_id: "my-ai-searcher-1681174227601".into(),
        zone: "us-central1-a".into(),
        machine_type: PHASE1_GCE_MACHINE_TYPE.into(),
        provisioning_model: GceProvisioningModel::Standard,
        disk_size_gb: 60,
        vm_image: "projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64".into(),
        service_account: "redorca-iso-builder@my-ai-searcher-1681174227601.iam.gserviceaccount.com"
            .into(),
        network: "global/networks/default".into(),
        bootstrap_sha256: hex::encode(Sha256::digest(SCRIPT)),
        bundle_gcs_uri: "gs://my-bucket/redorca/bundles/b1.tar.gz".into(),
        bundle_generation: "100".into(),
        bundle_sha256: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
        output_gcs_prefix: "gs://my-bucket/redorca/builds".into(),
        sleep_policy: SleepPolicy::StopOnSleep,
    }
}

fn valid_manifest(suffix: &str) -> Value {
    json!({
        "status": "SUCCEEDED",
        "build_id": format!("b-{suffix}"),
        "bundle_uri": "gs://my-bucket/redorca/bundles/b1.tar.gz",
        "bundle_generation": "100",
        "bundle_sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "iso_gcs_uri": format!("gs://my-bucket/redorca/builds/b-{suffix}/redorca-diag.iso"),
        "iso_generation": "1700000001",
        "sha256": "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"
    })
}

async fn admit(daemon: &DaemonHandle, now: i64, suffix: &str) -> String {
    let spec = sample_spec();
    let app_id = format!("app-{suffix}");
    let app = NewGceApproval {
        approval_id: app_id.clone(),
        profile_id: "per".into(),
        verified_subject_id: SUBJ.into(),
        owner_id: "RedOrca".into(),
        spec: spec.clone(),
        max_ttl_s: Seconds(3_600),
        max_reservation_uusd: MicroUsd(350_000),
        created_wall_s: now,
        expires_wall_s: now + 900,
        human_auth_nonce: format!("nonce-{suffix}"),
        canonical_request_sha256: "a".repeat(64),
    };
    daemon
        .ledger(move |w| w.issue_gce_approval(&app))
        .await
        .unwrap();
    let policy = AdmissionPolicy::default();
    let req = GceAdmissionRequest {
        idempotency_key: format!("k-{suffix}"),
        approval_id: app_id,
        build_id: format!("b-{suffix}"),
        spec,
        ttl_s: Seconds(3_600),
        tail_s: None,
        wall_s: now,
        monotonic_ns: 1_000_000_000,
    };
    let out = daemon
        .ledger(move |w| w.admit_gce_lease(&policy, &req))
        .await
        .unwrap();
    assert!(out.decision.allowed, "{:?}", out.decision.reasons);
    out.lease_id.unwrap()
}

#[tokio::test]
async fn happy_path_validated_manifest_triggers_delete_and_60s_minimum_settlement() {
    let st = Arc::new(Mutex::new(MockGcp::default()));
    let base = start_mock_gcp(st.clone()).await;
    let cfg = GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    };
    let auth = Arc::new(MockAuth {
        script: SCRIPT.to_vec(),
    });
    let shared = Arc::new(SharedGceState::new(0));
    let orch = GceOrchestrator::with_shared(HttpGceClient::new(cfg.clone()).unwrap(), auth.clone(), shared.clone());
    let mut stopper = GceStopWorker::with_shared(HttpGceClient::new(cfg).unwrap(), auth, shared);
    let (daemon, clock) = spawn_daemon(1_797_000_000);

    let lid = admit(&daemon, 1_797_000_000, "ok").await;
    orch.step(&daemon).await;
    orch.step(&daemon).await;
    let l1 = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(l1.state, GceLeaseState::Running);
    assert_eq!(l1.create_outcome, GceCreateOutcome::Succeeded);

    // Invalid manifest (wrong bundle hash) MUST be ignored.
    let mut bad = valid_manifest("ok");
    bad["bundle_sha256"] = json!("0".repeat(64));
    st.lock().unwrap().manifest_json = Some(bad);
    orch.step(&daemon).await;
    assert_eq!(
        daemon
            .ledger_read({
                let lid = lid.clone();
                move |w| w.gce_lease(&lid)
            })
            .await
            .unwrap()
            .unwrap()
            .state,
        GceLeaseState::Running
    );

    // Valid manifest triggers delete; 1s run settles at GCE 60s minimum ($0.315/h -> 5,250 uUSD).
    st.lock().unwrap().manifest_json = Some(valid_manifest("ok"));
    clock.advance(1);
    orch.step(&daemon).await;
    stopper.step(&daemon).await;
    let l2 = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(l2.state, GceLeaseState::Settled);
    assert_eq!(l2.settled_uusd, Some(MicroUsd(5_250)));
    assert_eq!(estimate_gce_cost_uusd(&l2, l2.started_wall_s.unwrap() + 1), MicroUsd(5_250));
    assert_eq!(st.lock().unwrap().deletes, 1);
    assert_eq!(daemon.open_gce_work_count().await.unwrap(), 0);
    daemon.shutdown().await;
}

#[tokio::test]
async fn stop_all_during_pending_create_holds_lease_until_vm_appears_and_is_deleted() {
    let st = Arc::new(Mutex::new(MockGcp {
        op_pending: true,
        ..Default::default()
    }));
    let base = start_mock_gcp(st.clone()).await;
    let cfg = GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    };
    let auth = Arc::new(MockAuth {
        script: SCRIPT.to_vec(),
    });
    let shared = Arc::new(SharedGceState::new(0));
    let orch = GceOrchestrator::with_shared(HttpGceClient::new(cfg.clone()).unwrap(), auth.clone(), shared.clone());
    let mut stopper = GceStopWorker::with_shared(HttpGceClient::new(cfg).unwrap(), auth, shared);
    let (daemon, clock) = spawn_daemon(1_797_000_000);

    let lid = admit(&daemon, 1_797_000_000, "race").await;
    orch.step(&daemon).await; // op-1 returned while op_pending=true -> instance 404 + empty list
    let ids = vec![lid.clone()];
    daemon
        .ledger_urgent(move |w| {
            w.record_stop_all_confirmed("test-race", &ids, "stop all", 1_797_000_005)
        })
        .await
        .unwrap();

    // Stop worker MUST NOT settle while operation is pending even though GET=404 & list=[].
    stopper.step(&daemon).await;
    let mid = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(mid.state, GceLeaseState::StopRequested);
    assert_eq!(mid.create_outcome, GceCreateOutcome::OperationPending);
    assert!(daemon.open_gce_work_count().await.unwrap() > 0);

    // Late VM finishes creating; next stop worker pass deletes it and settles once.
    {
        let mut s = st.lock().unwrap();
        s.op_pending = false;
        s.instance_present = true;
    }
    clock.advance(120);
    stopper.step(&daemon).await;
    let done = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.state, GceLeaseState::Settled);
    assert_eq!(st.lock().unwrap().deletes, 1);
    assert_eq!(daemon.open_gce_work_count().await.unwrap(), 0);
    daemon.shutdown().await;
}

#[tokio::test]
async fn ambiguous_500_requires_two_absence_checks_and_catches_late_appearance() {
    let st = Arc::new(Mutex::new(MockGcp {
        insert_status: 500,
        ..Default::default()
    }));
    let base = start_mock_gcp(st.clone()).await;
    let cfg = GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    };
    let auth = Arc::new(MockAuth {
        script: SCRIPT.to_vec(),
    });
    let shared = Arc::new(SharedGceState::new(0));
    let orch = GceOrchestrator::with_shared(HttpGceClient::new(cfg.clone()).unwrap(), auth.clone(), shared.clone());
    let mut stopper = GceStopWorker::with_shared(HttpGceClient::new(cfg).unwrap(), auth, shared);
    let (daemon, clock) = spawn_daemon(1_797_000_000);

    let lid = admit(&daemon, 1_797_000_000, "amb2").await;
    orch.step(&daemon).await; // 500 -> UNKNOWN / AMBIGUOUS (instance NOT yet visible!)
    let ids = vec![lid.clone()];
    daemon
        .ledger_urgent(move |w| {
            w.record_stop_all_confirmed("test-amb", &ids, "stop all", 1_797_000_010)
        })
        .await
        .unwrap();

    // First absence check sees 404 + empty list -> MUST NOT settle yet!
    stopper.step(&daemon).await;
    let after1 = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after1.state, GceLeaseState::StopRequested);
    assert_eq!(after1.absence_checks, 1);

    // VM appears AFTER first absence check -> next pass catches and deletes it, resets absence,
    // and then requires fresh absence checks before settling.
    st.lock().unwrap().instance_present = true;
    clock.advance(120);
    stopper.step(&daemon).await;
    assert_eq!(st.lock().unwrap().deletes, 1);
    clock.advance(120);
    stopper.step(&daemon).await;
    let done = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.state, GceLeaseState::Settled);
    assert_eq!(daemon.open_gce_work_count().await.unwrap(), 0);
    daemon.shutdown().await;
}

#[tokio::test]
async fn foreign_instance_collision_refuses_blind_delete_and_sets_reconciliation_hold() {
    let st = Arc::new(Mutex::new(MockGcp {
        insert_status: 500,
        ..Default::default()
    }));
    let base = start_mock_gcp(st.clone()).await;
    let cfg = GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    };
    let auth = Arc::new(MockAuth {
        script: SCRIPT.to_vec(),
    });
    let shared = Arc::new(SharedGceState::new(0));
    let orch = GceOrchestrator::with_shared(HttpGceClient::new(cfg.clone()).unwrap(), auth.clone(), shared.clone());
    let mut stopper = GceStopWorker::with_shared(HttpGceClient::new(cfg).unwrap(), auth, shared);
    let (daemon, clock) = spawn_daemon(1_797_000_000);

    let lid = admit(&daemon, 1_797_000_000, "col").await;
    orch.step(&daemon).await;
    {
        let mut s = st.lock().unwrap();
        s.instance_present = true;
        s.instance_labels = json!({"managed-by":"someone-else"});
    }
    let ids = vec![lid.clone()];
    daemon
        .ledger_urgent(move |w| {
            w.record_stop_all_confirmed("test-col", &ids, "stop", 1_797_000_005)
        })
        .await
        .unwrap();
    clock.advance(5);
    stopper.step(&daemon).await;
    assert_eq!(st.lock().unwrap().deletes, 0);
    assert!(daemon.latest_snapshot().reconciliation_pending);
    daemon.shutdown().await;
}

#[tokio::test]
async fn running_single_404_does_not_confirm_release_if_list_still_shows_instance() {
    let st = Arc::new(Mutex::new(MockGcp::default()));
    let base = start_mock_gcp(st.clone()).await;
    let cfg = GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    };
    let auth = Arc::new(MockAuth {
        script: SCRIPT.to_vec(),
    });
    let shared = Arc::new(SharedGceState::new(0));
    let orch = GceOrchestrator::with_shared(HttpGceClient::new(cfg).unwrap(), auth, shared);
    let (daemon, _clock) = spawn_daemon(1_797_000_000);

    let lid = admit(&daemon, 1_797_000_000, "list404").await;
    orch.step(&daemon).await;
    orch.step(&daemon).await;
    let name = st.lock().unwrap().instance_name.clone();
    {
        let mut s = st.lock().unwrap();
        s.instance_present = false;
        s.list_always_contains = Some(name);
    }
    orch.step(&daemon).await;
    let l = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(l.state, GceLeaseState::Running);
    daemon.shutdown().await;
}

#[tokio::test]
async fn expired_reserved_lease_is_voided_instead_of_dispatched_on_restart() {
    let st = Arc::new(Mutex::new(MockGcp::default()));
    let base = start_mock_gcp(st.clone()).await;
    let cfg = GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    };
    let auth = Arc::new(MockAuth {
        script: SCRIPT.to_vec(),
    });
    let orch = GceOrchestrator::new(HttpGceClient::new(cfg).unwrap(), auth);
    let (daemon, clock) = spawn_daemon(1_797_000_000);

    let lid = admit(&daemon, 1_797_000_000, "exp").await;
    clock.advance(3_601); // past deadline before orch runs!
    orch.step(&daemon).await;
    assert_eq!(st.lock().unwrap().inserts, 0);
    let l = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(l.state, GceLeaseState::Voided);
    daemon.shutdown().await;
}

#[tokio::test]
async fn request_gce_build_is_refused_when_workers_unavailable() {
    let writer = LedgerWriter::open_in_memory(1_797_000_000).unwrap();
    let engine = CockpitEngine::new(writer, AdmissionPolicy::default());
    let clock = Arc::new(FixedClock::new(1_797_000_000, 1_000_000_000));
    let daemon = DaemonHandle::spawn_runtime(
        engine,
        RuntimeServices {
            clock,
            provider: None,
        },
        None,
    )
    .unwrap();
    // Do NOT call mark_gce_workers_ready().
    let env = PublicIpcEnvelope {
        protocol_version: PROTOCOL_VERSION_V4,
        idempotency_key: "unavail-1".into(),
        caller: "local.ultra-cockpit.menubar".into(),
        human_auth: None,
        request: PublicIpcRequest::RequestGceBuild(ultra_contract::GceLeaseRequest {
            spec: sample_spec(),
            ttl_s: Seconds(3_600),
            tail_s: None,
            approval_id: "app-none".into(),
            build_id: "b-unavail".into(),
        }),
    };
    let resp = daemon.dispatch_v4(env).await;
    assert!(!resp.ok);
    daemon.shutdown().await;
}

#[tokio::test]
async fn reaper_stops_overdue_gce_lease() {
    let (daemon, _clock) = spawn_daemon(1_797_000_000);
    let lid = admit(&daemon, 1_797_000_000, "reap").await;
    let id_c = lid.clone();
    daemon
        .ledger(move |w| {
            let _ = w.begin_gce_create_send(&id_c, 1_797_000_001, 1_000_000_000)?;
            w.raw_connection().execute(
                "UPDATE gce_leases SET deadline_wall_s = 1796999999 WHERE lease_id = ?1",
                [id_c.as_str()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut reaper = Reaper::default();
    let _ = reaper.step(&daemon).await.unwrap();
    let lease = daemon
        .ledger_read(move |w| w.gce_lease(&lid))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lease.state, GceLeaseState::StopRequested);
    daemon.shutdown().await;
}

#[tokio::test]
async fn op_lookup_failure_during_quiet_window_blocks_settlement_and_catches_late_vm() {
    let st = Arc::new(Mutex::new(MockGcp {
        insert_status: 500,
        ops_status: 500,
        ..Default::default()
    }));
    let base = start_mock_gcp(st.clone()).await;
    let cfg = GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    };
    let auth = Arc::new(MockAuth {
        script: SCRIPT.to_vec(),
    });
    let shared = Arc::new(SharedGceState::new(60));
    let orch = GceOrchestrator::with_shared(HttpGceClient::new(cfg.clone()).unwrap(), auth.clone(), shared.clone());
    let mut stopper = GceStopWorker::with_shared(HttpGceClient::new(cfg).unwrap(), auth, shared);
    let (daemon, clock) = spawn_daemon(1_797_000_000);

    let lid = admit(&daemon, 1_797_000_000, "op500").await;
    orch.step(&daemon).await; // 500 -> AMBIGUOUS
    let ids = vec![lid.clone()];
    daemon
        .ledger_urgent(move |w| w.record_stop_all_confirmed("k-op500", &ids, "stop", 1_797_000_005))
        .await
        .unwrap();

    // Even across 2+ checks and >60s quiet period, ops_status=500 MUST prevent absence/settlement.
    stopper.step(&daemon).await;
    clock.advance(90);
    stopper.step(&daemon).await;
    orch.step(&daemon).await;
    let held = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(held.state, GceLeaseState::StopRequested);
    assert_eq!(held.absence_checks, 0);

    // Ops lookup recovers and the late VM appears -> numeric ID persisted, VM deleted, settled.
    {
        let mut s = st.lock().unwrap();
        s.ops_status = 200;
        s.instance_present = true;
    }
    clock.advance(65);
    stopper.step(&daemon).await;
    assert_eq!(st.lock().unwrap().deletes, 1);
    clock.advance(5);
    stopper.step(&daemon).await;
    let done = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.state, GceLeaseState::Settled);
    assert_eq!(done.numeric_instance_id.as_deref(), Some("777"));
    assert_eq!(st.lock().unwrap().deletes, 1);
    assert_eq!(daemon.open_gce_work_count().await.unwrap(), 0);
    daemon.shutdown().await;
}

#[tokio::test]
async fn stop_all_between_dispatch_commit_and_insert_reply_waits_for_in_flight_guard() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let st = Arc::new(Mutex::new(MockGcp {
        insert_entered: Some(entered.clone()),
        insert_release: Some(release.clone()),
        ..Default::default()
    }));
    let base = start_mock_gcp(st.clone()).await;
    let cfg = GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    };
    let auth = Arc::new(MockAuth {
        script: SCRIPT.to_vec(),
    });
    let shared = Arc::new(SharedGceState::new(0));
    let orch = Arc::new(GceOrchestrator::with_shared(
        HttpGceClient::new(cfg.clone()).unwrap(),
        auth.clone(),
        shared.clone(),
    ));
    let mut stopper = GceStopWorker::with_shared(HttpGceClient::new(cfg).unwrap(), auth, shared);
    let (daemon, clock) = spawn_daemon(1_797_000_000);

    let lid = admit(&daemon, 1_797_000_000, "inflight").await;
    let orch_task = {
        let orch = orch.clone();
        let d = daemon.clone();
        tokio::spawn(async move { orch.step(&d).await })
    };
    entered.notified().await;

    // DISPATCHED is committed and POST is paused in flight; Stop All MUST hold.
    let ids = vec![lid.clone()];
    daemon
        .ledger_urgent(move |w| w.record_stop_all_confirmed("k-inf", &ids, "stop", 1_797_000_002))
        .await
        .unwrap();
    stopper.step(&daemon).await;
    let mid = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(mid.state, GceLeaseState::StopRequested);
    assert_eq!(mid.create_outcome, GceCreateOutcome::Dispatched);
    assert!(mid.release_confirmed_wall_s.is_none());

    // Release POST; VM now exists and stop worker deletes & settles cleanly.
    release.notify_one();
    orch_task.await.unwrap();
    clock.advance(5);
    stopper.step(&daemon).await;
    let done = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.state, GceLeaseState::Settled);
    assert_eq!(st.lock().unwrap().deletes, 1);
    assert_eq!(daemon.open_gce_work_count().await.unwrap(), 0);
    daemon.shutdown().await;
}

#[tokio::test]
async fn selects_only_matching_client_operation_id_and_rejects_bad_manifests() {
    let st = Arc::new(Mutex::new(MockGcp {
        insert_status: 500,
        ..Default::default()
    }));
    let base = start_mock_gcp(st.clone()).await;
    let cfg = GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    };
    let auth = Arc::new(MockAuth {
        script: SCRIPT.to_vec(),
    });
    let shared = Arc::new(SharedGceState::new(0));
    let orch = GceOrchestrator::with_shared(HttpGceClient::new(cfg.clone()).unwrap(), auth.clone(), shared.clone());
    let mut stopper = GceStopWorker::with_shared(HttpGceClient::new(cfg).unwrap(), auth, shared);
    let (daemon, clock) = spawn_daemon(1_797_000_000);

    let lid = admit(&daemon, 1_797_000_000, "opid").await;
    orch.step(&daemon).await; // 500 -> AMBIGUOUS
    let lease = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    let target = format!(".../instances/{}", lease.instance_name);
    st.lock().unwrap().custom_ops = Some(json!({
        "items": [
            {
                "name": "op-foreign",
                "clientOperationId": "other-uuid",
                "status": "DONE",
                "error": { "errors": [{ "code": "QUOTA_EXCEEDED" }] },
                "targetLink": target
            },
            {
                "name": "op-mine",
                "clientOperationId": lease.request_uuid,
                "status": "RUNNING",
                "targetLink": target
            }
        ]
    }));

    // Unrelated DoneError MUST NOT void the lease; matching Pending op moves it to OPERATION_PENDING.
    orch.step(&daemon).await;
    let l1 = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(l1.create_outcome, GceCreateOutcome::OperationPending);
    assert_eq!(l1.create_operation_name.as_deref(), Some("op-mine"));

    // Move to Running and verify invalid manifests (unrelated FAILED, prefix-only, non-.iso, gen 0) are ignored.
    {
        let mut s = st.lock().unwrap();
        s.custom_ops = Some(json!({
            "items": [{
                "name": "op-mine",
                "clientOperationId": lease.request_uuid,
                "status": "DONE",
                "targetLink": target
            }]
        }));
        s.instance_present = true;
        s.op_pending = false;
    }
    orch.step(&daemon).await;
    let mut bad_failed = valid_manifest("opid");
    bad_failed["status"] = json!("FAILED");
    bad_failed["build_id"] = json!("wrong-build");
    let mut bad_prefix = valid_manifest("opid");
    bad_prefix["iso_gcs_uri"] = json!("gs://my-bucket/redorca/builds/b-opid/");
    let mut bad_ext = valid_manifest("opid");
    bad_ext["iso_gcs_uri"] = json!("gs://my-bucket/redorca/builds/b-opid/notes.txt");
    let mut bad_gen0 = valid_manifest("opid");
    bad_gen0["iso_generation"] = json!("0");
    for bad in [bad_failed, bad_prefix, bad_ext, bad_gen0] {
        st.lock().unwrap().manifest_json = Some(bad);
        orch.step(&daemon).await;
        let cur = daemon
            .ledger_read({
                let lid = lid.clone();
                move |w| w.gce_lease(&lid)
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cur.state, GceLeaseState::Running);
    }

    // Valid manifest triggers stop & clean settlement.
    st.lock().unwrap().manifest_json = Some(valid_manifest("opid"));
    clock.advance(5);
    orch.step(&daemon).await;
    stopper.step(&daemon).await;
    let done = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.state, GceLeaseState::Settled);
    assert_eq!(daemon.open_gce_work_count().await.unwrap(), 0);
    daemon.shutdown().await;
}

#[tokio::test]
async fn concurrent_crash_recovery_preserves_operation_pending_on_late_empty_lookup() {
    let st = Arc::new(Mutex::new(MockGcp::default()));
    let base = start_mock_gcp(st.clone()).await;
    let cfg = GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    };
    let auth = Arc::new(MockAuth {
        script: SCRIPT.to_vec(),
    });
    let shared = Arc::new(SharedGceState::new(0));
    let mut stopper = GceStopWorker::with_shared(HttpGceClient::new(cfg).unwrap(), auth, shared);
    let (daemon, clock) = spawn_daemon(1_797_000_000);

    let lid = admit(&daemon, 1_797_000_000, "conc").await;
    let lease = daemon
        .ledger({
            let lid = lid.clone();
            move |w| {
                let _ = w.begin_gce_create_send(&lid, 1_797_000_001, 1_000_000_000)?;
                w.record_gce_stop_targets(&[lid.clone()], "stop", 1_797_000_002)?;
                w.gce_lease(&lid)
            }
        })
        .await
        .unwrap()
        .unwrap();
    // First recovery lookup (stop worker) sees matching Pending operation; record OPERATION_PENDING.
    let target = format!(".../instances/{}", lease.instance_name);
    {
        let mut s = st.lock().unwrap();
        s.op_pending = true;
        s.custom_ops = Some(json!({
            "items": [{
                "name": "op-survive",
                "clientOperationId": lease.request_uuid,
                "status": "RUNNING",
                "targetLink": target
            }]
        }));
    }
    stopper.step(&daemon).await;
    // Now a concurrent lookup saw stale empty op list from an earlier DISPATCHED read; store MUST keep OPERATION_PENDING.
    {
        let id = lid.clone();
        daemon
            .ledger(move |w| w.record_gce_create_ambiguous(&id, "late empty list", 1_797_000_010))
            .await
            .unwrap();
    }
    let mid = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(mid.create_outcome, GceCreateOutcome::OperationPending);
    assert_eq!(mid.create_operation_name.as_deref(), Some("op-survive"));

    // While op-survive is pending, stop worker refuses to release even after 60s.
    clock.advance(90);
    stopper.step(&daemon).await;
    let still = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(still.state, GceLeaseState::StopRequested);
    assert_eq!(still.create_outcome, GceCreateOutcome::OperationPending);
    daemon.shutdown().await;
}

#[tokio::test]
async fn intervening_list_presence_resets_consecutive_absence_count_in_reconcile_unknown() {
    let st = Arc::new(Mutex::new(MockGcp {
        insert_status: 500,
        ..Default::default()
    }));
    let base = start_mock_gcp(st.clone()).await;
    let cfg = GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    };
    let auth = Arc::new(MockAuth {
        script: SCRIPT.to_vec(),
    });
    let shared = Arc::new(SharedGceState::new(60));
    let orch = GceOrchestrator::with_shared(HttpGceClient::new(cfg).unwrap(), auth, shared);
    let (daemon, clock) = spawn_daemon(1_797_000_000);

    let lid = admit(&daemon, 1_797_000_000, "consec").await;
    orch.step(&daemon).await; // 500 -> UNKNOWN / AMBIGUOUS
    let name = st.lock().unwrap().instance_name.clone();

    // Check #1: GET=404 and list=[] -> absence_checks == 1.
    orch.step(&daemon).await;
    assert_eq!(
        daemon
            .ledger_read({
                let lid = lid.clone();
                move |w| w.gce_lease(&lid)
            })
            .await
            .unwrap()
            .unwrap()
            .absence_checks,
        1
    );

    // Intervening observation: GET=404 but list still shows instance -> MUST reset to 0!
    st.lock().unwrap().list_always_contains = Some(name);
    clock.advance(70);
    orch.step(&daemon).await;
    assert_eq!(
        daemon
            .ledger_read({
                let lid = lid.clone();
                move |w| w.gce_lease(&lid)
            })
            .await
            .unwrap()
            .unwrap()
            .absence_checks,
        0
    );

    // Next absence check records 1 (NOT 2), so MUST NOT confirm release yet.
    st.lock().unwrap().list_always_contains = None;
    orch.step(&daemon).await;
    let after1 = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after1.state, GceLeaseState::Unknown);
    assert_eq!(after1.absence_checks, 1);

    // Second consecutive absent check confirms release; next step settles with 0 open work.
    clock.advance(5);
    orch.step(&daemon).await;
    orch.step(&daemon).await;
    let done = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.state, GceLeaseState::Settled);
    assert_eq!(daemon.open_gce_work_count().await.unwrap(), 0);
    daemon.shutdown().await;
}

#[tokio::test]
async fn adoption_without_valid_numeric_id_sets_hold_instead_of_running() {
    let st = Arc::new(Mutex::new(MockGcp {
        omit_instance_id: true,
        ..Default::default()
    }));
    let base = start_mock_gcp(st.clone()).await;
    let cfg = GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    };
    let auth = Arc::new(MockAuth {
        script: SCRIPT.to_vec(),
    });
    let orch = GceOrchestrator::new(HttpGceClient::new(cfg).unwrap(), auth);
    let (daemon, _clock) = spawn_daemon(1_797_000_000);

    let lid = admit(&daemon, 1_797_000_000, "noid").await;
    orch.step(&daemon).await; // op-1 accepted
    orch.step(&daemon).await; // op-1 DONE, GET instance has no id -> hold!
    let l = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(l.state, GceLeaseState::Starting);
    assert!(daemon.latest_snapshot().reconciliation_pending);
    daemon.shutdown().await;
}

#[tokio::test]
async fn worker_exit_and_panic_clear_readiness_and_refuse_admission() {
    let st = Arc::new(Mutex::new(MockGcp::default()));
    let base = start_mock_gcp(st).await;
    let cfg = GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    };
    let auth = Arc::new(MockAuth {
        script: SCRIPT.to_vec(),
    });
    let (daemon, _clock) = spawn_daemon(1_797_000_000);
    assert!(daemon.gce_workers_ready());

    // Issue a valid approval so refusal proves the worker-unavailable gate specifically.
    let spec = sample_spec();
    let app = NewGceApproval {
        approval_id: "app-valid-exit".into(),
        profile_id: "per".into(),
        verified_subject_id: SUBJ.into(),
        owner_id: "RedOrca".into(),
        spec: spec.clone(),
        max_ttl_s: Seconds(3_600),
        max_reservation_uusd: MicroUsd(350_000),
        created_wall_s: 1_797_000_000,
        expires_wall_s: 1_797_000_900,
        human_auth_nonce: "nonce-valid-exit".into(),
        canonical_request_sha256: "a".repeat(64),
    };
    daemon.ledger(move |w| w.issue_gce_approval(&app)).await.unwrap();

    let (tx, rx) = tokio::sync::watch::channel(false);
    let orch = GceOrchestrator::new(HttpGceClient::new(cfg).unwrap(), auth);
    let h = tokio::spawn(run_gce_orchestrator(daemon.clone(), orch, rx));
    tx.send(true).unwrap();
    h.await.unwrap();
    assert!(!daemon.gce_workers_ready());

    let build_env = PublicIpcEnvelope {
        protocol_version: PROTOCOL_VERSION_V4,
        idempotency_key: "after-exit".into(),
        caller: "local.ultra-cockpit.menubar".into(),
        human_auth: None,
        request: PublicIpcRequest::RequestGceBuild(ultra_contract::GceLeaseRequest {
            spec,
            ttl_s: Seconds(3_600),
            tail_s: None,
            approval_id: "app-valid-exit".into(),
            build_id: "b-after-exit".into(),
        }),
    };
    let resp_exit = daemon.dispatch_v4(build_env.clone()).await;
    assert!(!resp_exit.ok);
    match resp_exit.payload {
        ultra_contract::PublicIpcPayload::Error { message, .. } => {
            assert!(message.contains("GCE workers are unavailable"), "{message}");
        }
        other => panic!("expected Error payload, got {other:?}"),
    }

    daemon.mark_gce_workers_ready();
    assert!(daemon.gce_workers_ready());
    let d_panic = daemon.clone();
    let panic_handle = tokio::spawn(async move {
        let _guard = GceWorkerExitGuard::new(d_panic);
        panic!("simulated worker panic");
    });
    assert!(panic_handle.await.is_err());
    assert!(!daemon.gce_workers_ready());
    let resp_panic = daemon.dispatch_v4(build_env).await;
    assert!(!resp_panic.ok);
    match resp_panic.payload {
        ultra_contract::PublicIpcPayload::Error { message, .. } => {
            assert!(message.contains("GCE workers are unavailable"), "{message}");
        }
        other => panic!("expected Error payload, got {other:?}"),
    }
    daemon.shutdown().await;
}

#[tokio::test]
async fn direct_get_hold_resets_absence_count_for_stop_requested_and_unknown() {
    // Part 1: STOP_REQUESTED / AMBIGUOUS with missing-ID and ownership-mismatch direct GETs.
    let st = Arc::new(Mutex::new(MockGcp {
        insert_status: 500,
        ..Default::default()
    }));
    let base = start_mock_gcp(st.clone()).await;
    let cfg = GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    };
    let auth = Arc::new(MockAuth {
        script: SCRIPT.to_vec(),
    });
    let shared = Arc::new(SharedGceState::new(60));
    let orch = GceOrchestrator::with_shared(
        HttpGceClient::new(cfg.clone()).unwrap(),
        auth.clone(),
        shared.clone(),
    );
    let mut stopper = GceStopWorker::with_shared(HttpGceClient::new(cfg).unwrap(), auth, shared);
    let (daemon, clock) = spawn_daemon(1_797_000_000);

    let lid = admit(&daemon, 1_797_000_000, "hold-stop").await;
    orch.step(&daemon).await; // 500 -> UNKNOWN / AMBIGUOUS
    let ids = vec![lid.clone()];
    daemon
        .ledger_urgent(move |w| w.record_stop_all_confirmed("k-hold-stop", &ids, "stop", 1_797_000_002))
        .await
        .unwrap();

    // Check #1 -> absence_checks == 1.
    stopper.step(&daemon).await;
    assert_eq!(
        daemon
            .ledger_read({
                let lid = lid.clone();
                move |w| w.gce_lease(&lid)
            })
            .await
            .unwrap()
            .unwrap()
            .absence_checks,
        1
    );

    // Intervening direct GET with missing numeric ID -> hold + absence_checks reset to 0!
    clock.advance(65);
    {
        let mut s = st.lock().unwrap();
        s.instance_present = true;
        s.omit_instance_id = true;
    }
    stopper.step(&daemon).await;
    let after_noid = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_noid.state, GceLeaseState::StopRequested);
    assert_eq!(after_noid.absence_checks, 0);

    // Next absence check records 1 (NOT 2) and MUST stay StopRequested.
    clock.advance(65);
    {
        let mut s = st.lock().unwrap();
        s.instance_present = false;
        s.omit_instance_id = false;
    }
    stopper.step(&daemon).await;
    let after_abs1 = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_abs1.state, GceLeaseState::StopRequested);
    assert_eq!(after_abs1.absence_checks, 1);

    // Intervening direct GET with foreign ownership labels -> hold + absence_checks reset to 0!
    let saved_labels = st.lock().unwrap().instance_labels.clone();
    {
        let mut s = st.lock().unwrap();
        s.instance_present = true;
        s.instance_labels = json!({"managed-by":"other"});
    }
    clock.advance(65);
    stopper.step(&daemon).await;
    let after_foreign = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_foreign.state, GceLeaseState::StopRequested);
    assert_eq!(after_foreign.absence_checks, 0);

    // Two consecutive complete absences settle cleanly with 0 open outbox work.
    {
        let mut s = st.lock().unwrap();
        s.instance_present = false;
        s.instance_labels = saved_labels;
    }
    clock.advance(65);
    stopper.step(&daemon).await;
    let after_reabs1 = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_reabs1.state, GceLeaseState::StopRequested);
    assert_eq!(after_reabs1.absence_checks, 1);
    clock.advance(65);
    stopper.step(&daemon).await;
    let done = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.state, GceLeaseState::Settled);
    assert_eq!(daemon.open_gce_work_count().await.unwrap(), 0);
    daemon.shutdown().await;

    // Part 2: UNKNOWN / AMBIGUOUS with missing-ID direct GET.
    let st2 = Arc::new(Mutex::new(MockGcp {
        insert_status: 500,
        ..Default::default()
    }));
    let base2 = start_mock_gcp(st2.clone()).await;
    let cfg2 = GceEndpointConfig {
        compute_base_url: base2.clone(),
        storage_base_url: base2,
        request_timeout: Duration::from_secs(5),
    };
    let orch2 = GceOrchestrator::with_shared(
        HttpGceClient::new(cfg2).unwrap(),
        Arc::new(MockAuth {
            script: SCRIPT.to_vec(),
        }),
        Arc::new(SharedGceState::new(60)),
    );
    let (daemon2, clock2) = spawn_daemon(1_797_000_000);
    let lid2 = admit(&daemon2, 1_797_000_000, "hold-unk").await;
    orch2.step(&daemon2).await; // 500 -> UNKNOWN / AMBIGUOUS
    orch2.step(&daemon2).await; // check #1 -> absence_checks == 1
    assert_eq!(
        daemon2
            .ledger_read({
                let lid2 = lid2.clone();
                move |w| w.gce_lease(&lid2)
            })
            .await
            .unwrap()
            .unwrap()
            .absence_checks,
        1
    );
    clock2.advance(65);
    {
        let mut s = st2.lock().unwrap();
        s.instance_present = true;
        s.omit_instance_id = true;
    }
    orch2.step(&daemon2).await; // hold + reset to 0
    assert_eq!(
        daemon2
            .ledger_read({
                let lid2 = lid2.clone();
                move |w| w.gce_lease(&lid2)
            })
            .await
            .unwrap()
            .unwrap()
            .absence_checks,
        0
    );
    {
        let mut s = st2.lock().unwrap();
        s.instance_present = false;
        s.omit_instance_id = false;
    }
    orch2.step(&daemon2).await; // back to 1, MUST stay Unknown
    let unk = daemon2
        .ledger_read({
            let lid2 = lid2.clone();
            move |w| w.gce_lease(&lid2)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unk.state, GceLeaseState::Unknown);
    assert_eq!(unk.absence_checks, 1);
    daemon2.shutdown().await;
}

#[tokio::test]
async fn malformed_or_mismatched_zone_operation_never_voids_or_settles_lease() {
    let st = Arc::new(Mutex::new(MockGcp {
        op_pending: true,
        ..Default::default()
    }));
    let base = start_mock_gcp(st.clone()).await;
    let cfg = GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    };
    let orch = GceOrchestrator::new(
        HttpGceClient::new(cfg).unwrap(),
        Arc::new(MockAuth {
            script: SCRIPT.to_vec(),
        }),
    );
    let (daemon, _clock) = spawn_daemon(1_797_000_000);
    let lid = admit(&daemon, 1_797_000_000, "bad-op").await;
    orch.step(&daemon).await; // op-1 -> OPERATION_PENDING

    for override_val in [
        json!({"name":"op-1","status":"DONE","error":{"errors":[{"code":"   "}]}}),
        json!({"name":"op-other","status":"DONE","error":{"errors":[{"code":"QUOTA_EXCEEDED"}]}}),
        json!({"name":"projects/other/zones/other-zone/operations/op-1","status":"DONE","error":{"errors":[{"code":"QUOTA_EXCEEDED"}]}}),
    ] {
        st.lock().unwrap().op_get_override = Some(override_val);
        orch.step(&daemon).await;
        let cur = daemon
            .ledger_read({
                let lid = lid.clone();
                move |w| w.gce_lease(&lid)
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cur.state, GceLeaseState::Starting);
        assert_eq!(cur.create_outcome, GceCreateOutcome::OperationPending);
        let spend_state: String = daemon
            .ledger_read(move |w| {
                w.raw_connection()
                    .query_row(
                        "SELECT state FROM gcp_spend_ledger WHERE entry_id = ?1",
                        [cur.spend_entry_id],
                        |r| r.get(0),
                    )
                    .map_err(Into::into)
            })
            .await
            .unwrap();
        assert_eq!(spend_state, "RESERVED");
    }
    daemon.shutdown().await;
}
