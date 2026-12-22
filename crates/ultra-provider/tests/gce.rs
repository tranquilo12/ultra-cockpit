use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use ultra_domain::{GceBuildSpec, GceProvisioningModel, PHASE1_GCE_MACHINE_TYPE, SleepPolicy};
use ultra_provider::{
    GceDeleteOutcome, GceEndpointConfig, GceInsertOutcome, GceInsertRequest, GceObserver,
    GceOperationState, GceProvisioner, GceTerminator, HttpGceClient, SecretToken,
};

#[derive(Default)]
struct MockState {
    inserts: Vec<(String, Value)>,
    deletes: Vec<String>,
    insert_mode: u16,
    op_error: bool,
    instance_present: bool,
    gcs_present: bool,
    paginated_instances: bool,
    malformed_items: bool,
    malformed_instance_entry: bool,
    invalid_page_token: bool,
    malformed_op_entry: bool,
    wrong_instance_name: bool,
    bad_instance_id: bool,
    op_override: Option<Value>,
}

async fn start_mock(state: Arc<Mutex<MockState>>) -> String {
    let app = Router::new()
        .route(
            "/compute/v1/projects/{project}/zones/{zone}/instances",
            post(
                |State(st): State<Arc<Mutex<MockState>>>,
                 Query(q): Query<std::collections::HashMap<String, String>>,
                 Json(body): Json<Value>| async move {
                    let mut s = st.lock().unwrap();
                    let req_id = q.get("requestId").cloned().unwrap_or_default();
                    s.inserts.push((req_id, body));
                    match s.insert_mode {
                        400 => (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error":{"errors":[{"reason":"invalid"}]}})),
                        ),
                        409 => (
                            StatusCode::CONFLICT,
                            Json(json!({"error":{"errors":[{"reason":"alreadyExists"}]}})),
                        ),
                        500 => (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({"error":{"message":"boom"}})),
                        ),
                        _ => (StatusCode::OK, Json(json!({"name":"op-123"}))),
                    }
                },
            )
            .get(
                |State(st): State<Arc<Mutex<MockState>>>,
                 Query(q): Query<std::collections::HashMap<String, String>>| async move {
                    let s = st.lock().unwrap();
                    if s.malformed_items {
                        return (StatusCode::OK, Json(json!({"items":"not-an-array"})));
                    }
                    if s.malformed_instance_entry {
                        return (StatusCode::OK, Json(json!({"items":[{"status":"RUNNING"}]})));
                    }
                    if s.invalid_page_token {
                        return (StatusCode::OK, Json(json!({"items":[],"nextPageToken":123})));
                    }
                    if s.paginated_instances {
                        return if q.get("pageToken").map(String::as_str) == Some("p2") {
                            (
                                StatusCode::OK,
                                Json(json!({"items":[{"name":"uc-iso-page2","id":"222","status":"RUNNING","labels":{"managed-by":"ultra-cockpit","ultra-lease-id":"gce-1","build-id":"b1"}}]})),
                            )
                        } else {
                            (
                                StatusCode::OK,
                                Json(json!({"items":[{"name":"uc-iso-page1","id":"111","status":"RUNNING"}],"nextPageToken":"p2"})),
                            )
                        };
                    }
                    if s.instance_present {
                        (
                            StatusCode::OK,
                            Json(json!({"items":[{"name":"uc-iso-1","id":"999","status":"RUNNING","labels":{"managed-by":"ultra-cockpit","ultra-lease-id":"gce-1","build-id":"b1"}}]})),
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
                |State(st): State<Arc<Mutex<MockState>>>, Path((_, _, name)): Path<(String, String, String)>| async move {
                    let s = st.lock().unwrap();
                    if s.instance_present {
                        let ret_name = if s.wrong_instance_name { "uc-other" } else { name.as_str() };
                        let ret_id = if s.bad_instance_id { "not-a-number" } else { "999" };
                        (
                            StatusCode::OK,
                            Json(json!({"name":ret_name,"id":ret_id,"status":"RUNNING","labels":{"managed-by":"ultra-cockpit","ultra-lease-id":"gce-1","build-id":"b1"}})),
                        )
                    } else {
                        (StatusCode::NOT_FOUND, Json(json!({})))
                    }
                },
            )
            .delete(
                |State(st): State<Arc<Mutex<MockState>>>, Path((_, _, name)): Path<(String, String, String)>| async move {
                    let mut s = st.lock().unwrap();
                    s.deletes.push(name);
                    if s.instance_present {
                        s.instance_present = false;
                        (StatusCode::OK, Json(json!({"name":"del-op-1"})))
                    } else {
                        (StatusCode::NOT_FOUND, Json(json!({})))
                    }
                },
            ),
        )
        .route(
            "/compute/v1/projects/{project}/zones/{zone}/operations",
            get(|State(st): State<Arc<Mutex<MockState>>>| async move {
                let s = st.lock().unwrap();
                if s.invalid_page_token {
                    return (StatusCode::OK, Json(json!({"items":[],"nextPageToken":42})));
                }
                if s.malformed_op_entry {
                    return (StatusCode::OK, Json(json!({"items":[{"name":"op-bad"}]})));
                }
                (
                    StatusCode::OK,
                    Json(json!({"items":[
                        {"name":"op-other","status":"DONE","targetLink":".../instances/other"},
                        {"name":"op-match","status":"RUNNING","targetLink":"https://compute.googleapis.com/compute/v1/projects/p/zones/z/instances/uc-iso-1"}
                    ]})),
                )
            }),
        )
        .route(
            "/compute/v1/projects/{project}/zones/{zone}/operations/{op}",
            get(
                |State(st): State<Arc<Mutex<MockState>>>,
                 Path((_, _, op)): Path<(String, String, String)>| async move {
                    let s = st.lock().unwrap();
                    if let Some(ref ov) = s.op_override {
                        return (StatusCode::OK, Json(ov.clone()));
                    }
                    if s.op_error {
                        (
                            StatusCode::OK,
                            Json(json!({"name":op,"status":"DONE","error":{"errors":[{"code":"QUOTA_EXCEEDED"}]}})),
                        )
                    } else {
                        (StatusCode::OK, Json(json!({"name":op,"status":"DONE"})))
                    }
                },
            ),
        )
        .route(
            "/storage/v1/b/{bucket}/o/{object}",
            get(
                |State(st): State<Arc<Mutex<MockState>>>,
                 Query(q): Query<std::collections::HashMap<String, String>>| async move {
                    let s = st.lock().unwrap();
                    if !s.gcs_present {
                        return (StatusCode::NOT_FOUND, Json(json!({})));
                    }
                    if q.get("alt").map(String::as_str) == Some("media") {
                        (StatusCode::OK, Json(json!({"status":"SUCCEEDED","build_id":"b1"})))
                    } else {
                        (StatusCode::OK, Json(json!({"name":"manifest.json"})))
                    }
                },
            ),
        )
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

fn sample_req(script: &[u8], sha: &str) -> GceInsertRequest {
    GceInsertRequest {
        lease_id: "gce-1".into(),
        request_uuid: "11111111-1111-4111-8111-111111111111".into(),
        instance_name: "uc-iso-1".into(),
        build_id: "b1".into(),
        ttl_s: 3_600,
        bootstrap_script: script.to_vec(),
        spec: GceBuildSpec {
            profile_id: "per".into(),
            owner_id: "RedOrca".into(),
            project_id: "my-ai-searcher-1681174227601".into(),
            zone: "us-central1-a".into(),
            machine_type: PHASE1_GCE_MACHINE_TYPE.into(),
            provisioning_model: GceProvisioningModel::Standard,
            disk_size_gb: 60,
            vm_image: "projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64".into(),
            service_account: "redorca-iso-builder@my-ai-searcher-1681174227601.iam.gserviceaccount.com".into(),
            network: "global/networks/default".into(),
            bootstrap_sha256: sha.into(),
            bundle_gcs_uri: "gs://my-bucket/redorca/b.tar.gz".into(),
            bundle_generation: "42".into(),
            bundle_sha256: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
            output_gcs_prefix: "gs://my-bucket/redorca/builds".into(),
            sleep_policy: SleepPolicy::StopOnSleep,
        },
    }
}

#[tokio::test]
async fn gce_client_enforces_standard_machine_ttl_sha_pagination_and_ownership() {
    let state = Arc::new(Mutex::new(MockState::default()));
    let base = start_mock(state.clone()).await;
    let client = HttpGceClient::new(GceEndpointConfig {
        compute_base_url: base.clone(),
        storage_base_url: base,
        request_timeout: Duration::from_secs(5),
    })
    .unwrap();
    let tok = SecretToken::new("secret-token-never-logged");
    let script = b"#!/usr/bin/env bash\necho hi\n";
    let sha = hex::encode(Sha256::digest(script));

    // Pre-flight SHA mismatch and non-e2-standard-8 send ZERO HTTP requests.
    let bad = sample_req(script, &"0".repeat(64));
    assert!(client.insert_instance(&tok, &bad).await.is_err());
    let mut bad_mt = sample_req(script, &sha);
    bad_mt.spec.machine_type = "n2-standard-16".into();
    assert!(client.insert_instance(&tok, &bad_mt).await.is_err());
    assert!(state.lock().unwrap().inserts.is_empty());

    // Valid Standard insert carries lease label, maxRunDuration.seconds, DELETE, autoDelete=true.
    let req = sample_req(script, &sha);
    match client.insert_instance(&tok, &req).await.unwrap() {
        GceInsertOutcome::Accepted { operation_name } => assert_eq!(operation_name, "op-123"),
        other => panic!("expected Accepted, got {other:?}"),
    }
    let (req_id, payload) = state.lock().unwrap().inserts[0].clone();
    assert_eq!(req_id, req.request_uuid);
    assert_eq!(payload["scheduling"]["provisioningModel"], "STANDARD");
    assert_eq!(payload["scheduling"]["maxRunDuration"]["seconds"], "3600");
    assert_eq!(payload["scheduling"]["instanceTerminationAction"], "DELETE");
    assert_eq!(payload["disks"][0]["autoDelete"], true);
    assert_eq!(payload["labels"]["managed-by"], "ultra-cockpit");
    assert_eq!(payload["labels"]["ultra-lease-id"], "gce-1");

    // 400 -> DefiniteNonCreatingRefusal, 409 -> AlreadyExists, 500 -> Ambiguous.
    state.lock().unwrap().insert_mode = 400;
    assert!(matches!(
        client.insert_instance(&tok, &req).await.unwrap(),
        GceInsertOutcome::DefiniteNonCreatingRefusal { status: 400, .. }
    ));
    state.lock().unwrap().insert_mode = 409;
    assert!(matches!(
        client.insert_instance(&tok, &req).await.unwrap(),
        GceInsertOutcome::AlreadyExists
    ));
    state.lock().unwrap().insert_mode = 500;
    assert!(matches!(
        client.insert_instance(&tok, &req).await.unwrap(),
        GceInsertOutcome::Ambiguous {
            http_status: Some(500),
            ..
        }
    ));

    // Operation error inspection and list_insert_operations targetLink filter.
    assert_eq!(
        client.get_zone_operation(&tok, "p", "z", "op-123").await.unwrap(),
        GceOperationState::DoneOk
    );
    let ops = client.list_insert_operations(&tok, "p", "z", "uc-iso-1").await.unwrap();
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].name, "op-match");
    assert_eq!(ops[0].state, GceOperationState::Pending);

    state.lock().unwrap().op_error = true;
    assert!(matches!(
        client.get_zone_operation(&tok, "p", "z", "op-123").await.unwrap(),
        GceOperationState::DoneError { .. }
    ));
    state.lock().unwrap().op_error = false;
    for bad_op in [
        json!({"name":"op-123","status":"DONE","error":{"errors":[null]}}),
        json!({"name":"op-123","status":"DONE","error":{"errors":[]}}),
        json!({"name":"op-123","status":"DONE","error":{"errors":[{}]}}),
        json!({"name":"op-123","status":"DONE","error":{"errors":[{"code":"   "}]}}),
        json!({"name":"op-123","status":"DONE","error":{"errors":[{"code":"QUOTA_EXCEEDED"},{"code":"  "}]}}),
        json!({"name":"op-123","status":"BOGUS"}),
        json!({"status":"DONE"}),
        json!({"name":"op-wrong","status":"DONE","error":{"errors":[{"code":"QUOTA_EXCEEDED"}]}}),
        json!({"name":"projects/other/zones/other-zone/operations/op-123","status":"DONE","error":{"errors":[{"code":"QUOTA_EXCEEDED"}]}}),
    ] {
        state.lock().unwrap().op_override = Some(bad_op);
        assert!(client.get_zone_operation(&tok, "p", "z", "op-123").await.is_err());
    }
    state.lock().unwrap().op_override = None;

    // Pagination + malformed items rejection.
    state.lock().unwrap().paginated_instances = true;
    let paged = client.list_managed_instances(&tok, "p", "z").await.unwrap();
    assert_eq!(paged.len(), 2);
    assert_eq!(paged[1].name, "uc-iso-page2");
    assert!(paged[1].is_owned_by("gce-1", "b1"));
    assert!(!paged[1].is_owned_by("gce-other", "b1"));
    state.lock().unwrap().paginated_instances = false;
    state.lock().unwrap().malformed_items = true;
    assert!(client.list_managed_instances(&tok, "p", "z").await.is_err());
    state.lock().unwrap().malformed_items = false;

    state.lock().unwrap().malformed_instance_entry = true;
    assert!(client.list_managed_instances(&tok, "p", "z").await.is_err());
    state.lock().unwrap().malformed_instance_entry = false;

    state.lock().unwrap().invalid_page_token = true;
    assert!(client.list_managed_instances(&tok, "p", "z").await.is_err());
    assert!(client.list_insert_operations(&tok, "p", "z", "uc-iso-1").await.is_err());
    state.lock().unwrap().invalid_page_token = false;

    state.lock().unwrap().malformed_op_entry = true;
    assert!(client.list_insert_operations(&tok, "p", "z", "uc-iso-1").await.is_err());
    state.lock().unwrap().malformed_op_entry = false;

    // Delete & absence checks + GCS manifest existence & JSON download.
    state.lock().unwrap().instance_present = true;
    assert!(client.get_instance(&tok, "p", "z", "uc-iso-1").await.unwrap().is_some());
    state.lock().unwrap().wrong_instance_name = true;
    assert!(client.get_instance(&tok, "p", "z", "uc-iso-1").await.is_err());
    state.lock().unwrap().wrong_instance_name = false;
    state.lock().unwrap().bad_instance_id = true;
    assert!(client.get_instance(&tok, "p", "z", "uc-iso-1").await.is_err());
    state.lock().unwrap().bad_instance_id = false;
    assert!(matches!(
        client.delete_instance(&tok, "p", "z", "uc-iso-1", "uuid").await.unwrap(),
        GceDeleteOutcome::Accepted { .. }
    ));
    assert!(client.get_instance(&tok, "p", "z", "uc-iso-1").await.unwrap().is_none());
    assert!(matches!(
        client.delete_instance(&tok, "p", "z", "uc-iso-1", "uuid").await.unwrap(),
        GceDeleteOutcome::NotFound
    ));
    assert!(client.gcs_download_json(&tok, "gs://my-bucket/redorca/builds/b1/manifest.json").await.unwrap().is_none());
    state.lock().unwrap().gcs_present = true;
    let m = client
        .gcs_download_json(&tok, "gs://my-bucket/redorca/builds/b1/manifest.json")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(m["status"], "SUCCEEDED");
}
