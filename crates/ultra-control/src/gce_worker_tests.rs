use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use ultra_domain::{
    AdmissionPolicy, GceBuildSpec, GceLeaseState, GceProvisioningModel, MicroUsd,
    PHASE1_GCE_MACHINE_TYPE, Seconds, SleepPolicy,
};
use ultra_engine::{ClockSample, CockpitEngine, SystemClockSource};
use ultra_provider::{GceEndpointConfig, HttpGceClient, SecretToken};
use ultra_store::{GceAdmissionRequest, LedgerWriter, NewGceApproval};

use crate::gce_worker::{GceOrchestrator, GceRuntimeAuth, GceStopWorker};
use crate::reaper::Reaper;
use crate::runtime::{DaemonHandle, RuntimeServices};

const SUBJ: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const SCRIPT: &[u8] = b"#!/usr/bin/env bash\necho redorca\n";

struct FixedClock(ClockSample);

impl FixedClock {
    fn new(wall_s: i64, monotonic_ns: u64) -> Self {
        Self(ClockSample {
            boot_uuid: "test-boot".into(),
            uptime_ns: monotonic_ns,
            monotonic_ns,
            wall_s,
        })
    }
}

impl SystemClockSource for FixedClock {
    fn sample(&self) -> ClockSample {
        self.0.clone()
    }
}

struct MockAuth {
    script: Vec<u8>,
}

impl GceRuntimeAuth for MockAuth {
    fn bearer_token(
        &self,
        _project_id: &str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<SecretToken, String>> + Send + '_>,
    > {
        Box::pin(async { Ok(SecretToken::new("mock-tok")) })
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
    manifest_present: bool,
    deletes: usize,
    inserts: usize,
    late_create_after_500: bool,
}

async fn start_mock_gcp(st: Arc<Mutex<MockGcp>>) -> String {
    let app = Router::new()
        .route(
            "/compute/v1/projects/{project}/zones/{zone}/instances",
            post(
                |State(st): State<Arc<Mutex<MockGcp>>>, Json(body): Json<Value>| async move {
                    let mut s = st.lock().unwrap();
                    s.inserts += 1;
                    s.instance_name = body["name"].as_str().unwrap_or("").to_string();
                    match s.insert_status {
                        400 => (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error":{"errors":[{"reason":"QUOTA_EXCEEDED"}]}})),
                        ),
                        500 => {
                            if s.late_create_after_500 {
                                s.instance_present = true;
                            }
                            (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(json!({"error":{}})),
                            )
                        }
                        _ => {
                            s.instance_present = true;
                            (StatusCode::OK, Json(json!({"name":"op-1"})))
                        }
                    }
                },
            )
            .get(|State(st): State<Arc<Mutex<MockGcp>>>| async move {
                let s = st.lock().unwrap();
                if s.instance_present {
                    (
                        StatusCode::OK,
                        Json(json!({"items":[{"name":s.instance_name,"id":"777","status":"RUNNING"}]})),
                    )
                } else {
                    (StatusCode::OK, Json(json!({"items":[]})))
                }
            }),
        )
        .route(
            "/compute/v1/projects/{project}/zones/{zone}/instances/{name}",
            get(
                |State(st): State<Arc<Mutex<MockGcp>>>,
                 Path((_, _, name)): Path<(String, String, String)>| async move {
                    let s = st.lock().unwrap();
                    if s.instance_present && s.instance_name == name {
                        (
                            StatusCode::OK,
                            Json(json!({"name":name,"id":"777","status":"RUNNING"})),
                        )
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
            "/compute/v1/projects/{project}/zones/{zone}/operations/{op}",
            get(|| async { (StatusCode::OK, Json(json!({"status":"DONE"}))) }),
        )
        .route(
            "/storage/v1/b/{bucket}/o/{object}",
            get(|State(st): State<Arc<Mutex<MockGcp>>>| async move {
                if st.lock().unwrap().manifest_present {
                    (StatusCode::OK, Json(json!({"name":"manifest.json"})))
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

fn spawn_daemon(now_s: i64) -> DaemonHandle {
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
    DaemonHandle::spawn_runtime(
        engine,
        RuntimeServices {
            clock,
            provider: None,
        },
        None,
    )
    .unwrap()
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
async fn happy_path_manifest_triggers_immediate_delete_and_single_settlement() {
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
    let orch = GceOrchestrator::new(HttpGceClient::new(cfg.clone()).unwrap(), auth.clone());
    let mut stopper = GceStopWorker::new(HttpGceClient::new(cfg).unwrap(), auth);
    let daemon = spawn_daemon(1_797_000_000);

    let lid = admit(&daemon, 1_797_000_000, "ok").await;
    orch.step(&daemon).await; // dispatch insert -> STARTING
    orch.step(&daemon).await; // poll op -> RUNNING
    let l1 = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(l1.state, GceLeaseState::Running);
    assert_eq!(l1.numeric_instance_id.as_deref(), Some("777"));

    // Manifest appears -> immediate stop request -> delete -> release confirmed -> settled once.
    st.lock().unwrap().manifest_present = true;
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
    assert_eq!(st.lock().unwrap().deletes, 1);
    assert!(!st.lock().unwrap().instance_present);
    daemon.shutdown().await;
}

#[tokio::test]
async fn ambiguous_create_and_late_creation_are_reconciled_and_deleted_on_stop() {
    let st = Arc::new(Mutex::new(MockGcp {
        insert_status: 500,
        late_create_after_500: true,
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
    let orch = GceOrchestrator::new(HttpGceClient::new(cfg.clone()).unwrap(), auth.clone());
    let mut stopper = GceStopWorker::new(HttpGceClient::new(cfg).unwrap(), auth);
    let daemon = spawn_daemon(1_797_000_000);

    let lid = admit(&daemon, 1_797_000_000, "amb").await;
    orch.step(&daemon).await; // 500 -> UNKNOWN (reservation held!)
    let l1 = daemon
        .ledger_read({
            let lid = lid.clone();
            move |w| w.gce_lease(&lid)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(l1.state, GceLeaseState::Unknown);

    // StopAllConfirmed stops the UNKNOWN GCE lease, then stop worker discovers & deletes late VM.
    let ids = vec![lid.clone()];
    daemon
        .ledger_urgent(move |w| {
            w.record_stop_all_confirmed("test-all", &ids, "stop all", 1_797_000_010)
        })
        .await
        .unwrap();
    // Drifted list must be rejected.
    let bad = daemon
        .ledger_urgent(|w| {
            w.record_stop_all_confirmed("test-bad", &["wrong".into()], "stop all", 1_797_000_011)
        })
        .await;
    assert!(bad.is_err());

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
    assert_eq!(st.lock().unwrap().deletes, 1);
    daemon.shutdown().await;
}

#[tokio::test]
async fn reaper_stops_overdue_gce_lease() {
    let daemon = spawn_daemon(1_797_000_000);
    let lid = admit(&daemon, 1_797_000_000, "reap").await;
    // Mark started & overdue via deadline_wall_s.
    let id_c = lid.clone();
    daemon
        .ledger(move |w| {
            w.begin_gce_create_send(&id_c, 1_797_000_001)?;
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
