//! Scenario 7: the three loopback HTTP surfaces over real sockets, with a live lease behind them.

mod common;

use common::Harness;
use serde_json::{Value, json};
use ultra_contract::{
    PROTOCOL_VERSION_V4, PublicIpcEnvelope, PublicIpcPayload, PublicIpcRequest, PublicSnapshot,
};
use ultra_control::pwa::{HttpControlState, live_router, mcp_router, pwa_router};
use ultra_domain::LeaseState;

async fn serve(router: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    origin
}

/// The allowlisted view, checked for every private value that the daemon holds here.
fn check_public(harness: &Harness, value: Value) {
    let text = value.to_string();
    let snapshot: PublicSnapshot = serde_json::from_value(value).unwrap();
    assert_eq!(snapshot.protocol_version, PROTOCOL_VERSION_V4);
    assert_eq!(
        snapshot.daemon_instance_id,
        harness.daemon.daemon_instance_id()
    );
    assert_eq!(snapshot.active_leases.len(), 1);

    let full = harness.snapshot();
    let lease = &full.runtime_leases[0];
    let account = &full.accounts[0].profile;
    let private = [
        lease.verified_subject_id.clone().unwrap(),
        lease.runtime_id.clone().unwrap(),
        lease.job_label.clone(),
        account.keychain_service.clone(),
        account.keychain_account.clone(),
        account.gcp_project_id.clone().unwrap(),
        ultra_provider::simulator::PROXY_TOKEN.to_string(),
    ];
    let full_text = serde_json::to_string(&full).unwrap();
    for value in &private[..6] {
        assert!(full_text.contains(value), "the full snapshot lacks {value}");
    }
    for value in &private {
        assert!(!text.contains(value), "public JSON holds {value}: {text}");
    }
    assert!(!text.contains("runtimes/"), "{text}");
}

#[tokio::test]
async fn loopback_http_reads_an_allowlist_and_changes_nothing() {
    let harness = Harness::calibrated().await;
    let lease = harness.active_lease(3_600).await;
    let state = HttpControlState::new(harness.daemon.clone(), "operator-token".into());
    let mcp = serve(mcp_router(state.clone())).await;
    let pwa = serve(pwa_router(state.clone())).await;
    let live = serve(live_router(state)).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let call = |name: &'static str, arguments: Value| {
        let (client, url) = (client.clone(), format!("{mcp}/mcp"));
        async move {
            let response = client
                .post(url)
                .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                              "params": {"name": name, "arguments": arguments}}))
                .send()
                .await
                .unwrap();
            (
                response.status().as_u16(),
                response.json::<Value>().await.unwrap(),
            )
        }
    };
    for (tool, arguments) in [
        (
            "ultra_lease_request",
            json!({"idempotency_key": "12345678", "owner_id": "ultra-cockpit",
                   "accelerator": "L4", "ttl_s": 600, "job_label": "x"}),
        ),
        (
            "ultra_lease_stop",
            json!({"idempotency_key": "12345678", "lease_id": lease, "reason": "x"}),
        ),
        ("ultra_manifest_dispatch", json!({"lease_id": lease})),
    ] {
        let (status, body) = call(tool, arguments).await;
        assert_eq!(status, 403, "{tool}");
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("IPC v4"),
            "{tool}: {body}"
        );
    }
    let (status, body) = call("ultra_lease_status", json!({})).await;
    assert_eq!(status, 200);
    check_public(&harness, body["result"]["snapshot"].clone());

    for token in [None, Some("operator-token"), Some("wrong")] {
        let mut request = client
            .post(format!("{pwa}/api/kill"))
            .header("x-ultra-kill", "1")
            .header("x-ultra-nonce", "nonce-123456");
        if let Some(token) = token {
            request = request.header("x-ultra-operator-token", token);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status().as_u16(), 501, "{token:?}");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["error"], "kill_deferred_r4_1");
        assert_eq!(
            body["message"],
            "Remote PWA kill is deferred to Release 4.1; use the native HUD or UDS IPC v4."
        );
    }
    assert_eq!(
        harness.state(&lease),
        Some(LeaseState::Active),
        "nothing stopped"
    );

    for origin in [&pwa, &live] {
        let body: Value = client
            .get(format!("{origin}/api/snapshot"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        check_public(&harness, body);

        let mut events = client
            .get(format!("{origin}/api/events"))
            .send()
            .await
            .unwrap();
        let mut text = String::new();
        while !text.contains("\n\n") {
            let chunk = events.chunk().await.unwrap().unwrap();
            text.push_str(&String::from_utf8(chunk.to_vec()).unwrap());
        }
        let data = text
            .lines()
            .find_map(|line| line.strip_prefix("data:"))
            .unwrap();
        check_public(&harness, serde_json::from_str(data.trim()).unwrap());
    }
}

#[tokio::test]
async fn a_human_gated_request_needs_a_proof_for_exactly_its_values() {
    let harness = Harness::calibrated().await;
    let send = |request: PublicIpcRequest, version: u32| {
        let daemon = harness.daemon.clone();
        async move {
            daemon
                .dispatch_v4(PublicIpcEnvelope {
                    protocol_version: version,
                    idempotency_key: "k".into(),
                    caller: "test".into(),
                    human_auth: None,
                    request,
                })
                .await
        }
    };
    let code = |payload: PublicIpcPayload| match payload {
        PublicIpcPayload::Error { code, .. } => code,
        other => panic!("not an error: {other:?}"),
    };
    let note = PublicIpcRequest::ClearReconciliation { note: "x".into() };
    let response = send(note, PROTOCOL_VERSION_V4).await;
    assert_eq!(code(response.payload), "human_auth_required");
    let response = send(PublicIpcRequest::Ping, 3).await;
    assert_eq!(code(response.payload), "protocol_mismatch");

    let response = send(PublicIpcRequest::Ping, PROTOCOL_VERSION_V4).await;
    let PublicIpcPayload::Pong {
        daemon_instance_id,
        protocol_version,
        ..
    } = response.payload
    else {
        panic!("not a pong");
    };
    assert_eq!(daemon_instance_id, harness.daemon.daemon_instance_id());
    assert_eq!(protocol_version, PROTOCOL_VERSION_V4);

    // Stops and disconnects need no proof.
    let response = send(
        PublicIpcRequest::Disconnect {
            lease_id: "lease-none".into(),
            connection_id: None,
        },
        PROTOCOL_VERSION_V4,
    )
    .await;
    assert!(response.ok);
}
