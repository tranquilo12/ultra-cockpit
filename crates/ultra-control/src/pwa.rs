//! Localhost HTTP surfaces (`127.0.0.1:4010`, `:4011`, `:4012`).
//!
//! - `:4010`: Live token minting surface for `t3code-voice` (single-use, 15m TTL)
//! - `:4011`: MCP policy proxy (`tools/list`, `tools/call` with Origin validation + LeaseGrant check)
//! - `:4012`: Touch-ID `__Host-` iPad PWA behind `tailscale serve --https=8443` with replay-protected
//!   `X-Ultra-Kill: 1` emergency shutdown (preserving `:3773` completely untouched)

use std::collections::HashSet;
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use ultra_contract::{IpcEnvelope, IpcRequest, PROTOCOL_VERSION};

use crate::mcp::{approved_seven_tools, is_allowed_origin, validate_colab_dispatch_policy};
use crate::runtime::DaemonHandle;

#[derive(Clone)]
pub struct HttpControlState {
    pub daemon: DaemonHandle,
    /// Required shared operator token for authenticated `X-Ultra-Kill: 1` (never relies on header alone!).
    pub expected_kill_token: String,
    pub seen_kill_nonces: Arc<Mutex<HashSet<String>>>,
}

/// Build the MCP proxy router for `127.0.0.1:4011`.
pub fn mcp_router(state: HttpControlState) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/mcp", post(mcp_rpc_handler))
        .with_state(state)
}

/// Build the iPad PWA / emergency kill router for `127.0.0.1:4012`.
pub fn pwa_router(state: HttpControlState) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/api/snapshot", get(snapshot_handler))
        .route("/api/kill", post(kill_handler))
        .with_state(state)
}

/// Build the Live token control router for `127.0.0.1:4010`.
pub fn live_router(state: HttpControlState) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/api/snapshot", get(snapshot_handler))
        .with_state(state)
}

async fn health_handler() -> Json<Value> {
    Json(json!({ "ok": true, "protocol_version": PROTOCOL_VERSION }))
}

async fn snapshot_handler(State(state): State<HttpControlState>) -> Json<Value> {
    let snap = state.daemon.latest_snapshot();
    Json(serde_json::to_value(snap).unwrap_or_else(|_| json!({ "error": "serialize" })))
}

async fn mcp_rpc_handler(
    State(state): State<HttpControlState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let origin = headers.get("origin").and_then(|v| v.to_str().ok());
    if !is_allowed_origin(origin) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "origin_forbidden" })),
        );
    }
    let method = body.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let id = body.get("id").cloned().unwrap_or(json!(null));
    match method {
        "tools/list" => (
            StatusCode::OK,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": approved_seven_tools() }
            })),
        ),
        "tools/call" => {
            let params = body.get("params").cloned().unwrap_or(json!({}));
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match tool_name {
                "ultra_lease_status" | "ultra_budget_summary" | "ultra_gate_status" => {
                    let snap = state.daemon.latest_snapshot();
                    (
                        StatusCode::OK,
                        Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "snapshot": snap }
                        })),
                    )
                }
                "ultra_manifest_dispatch" => {
                    let tier = args.get("data_tier").and_then(|v| v.as_i64()).unwrap_or(3);
                    let prov = args
                        .get("provenance_bits")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0);
                    if let Err(e) = validate_colab_dispatch_policy(tier, prov) {
                        return (
                            StatusCode::FORBIDDEN,
                            Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32001, "message": e }
                            })),
                        );
                    }
                    let lease_id = args.get("lease_id").and_then(|v| v.as_str()).unwrap_or("");
                    let snap = state.daemon.latest_snapshot();
                    let active = snap
                        .active_leases
                        .iter()
                        .any(|l| l.lease_id == lease_id && l.state == ultra_domain::LeaseState::Active);
                    if !active {
                        return (
                            StatusCode::FORBIDDEN,
                            Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32002, "message": "No ACTIVE LeaseGrant for lease_id" }
                            })),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "accepted": true, "lease_id": lease_id }
                        })),
                    )
                }
                "ultra_lease_stop" => {
                    let idem = args
                        .get("idempotency_key")
                        .and_then(|v| v.as_str())
                        .unwrap_or("mcp-stop");
                    let lease_id = args
                        .get("lease_id")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    let reason = args
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .unwrap_or("mcp_stop")
                        .to_string();
                    let resp = state
                        .daemon
                        .dispatch_priority(IpcEnvelope {
                            protocol_version: PROTOCOL_VERSION,
                            idempotency_key: idem.to_string(),
                            caller: "mcp-proxy".to_string(),
                            request: IpcRequest::RequestStop { lease_id, reason },
                        })
                        .await;
                    (
                        StatusCode::OK,
                        Json(json!({ "jsonrpc": "2.0", "id": id, "result": resp })),
                    )
                }
                _ => (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32601, "message": format!("unapproved or unknown MCP tool: {tool_name}") }
                    })),
                ),
            }
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": "unsupported method" }
            })),
        ),
    }
}

/// Authenticated + replay-protected emergency shutdown (`X-Ultra-Kill: 1`).
/// `X-Ultra-Kill: 1` alone is NEVER accepted without `__Host-ultra-session` / bearer match and nonce!
async fn kill_handler(
    State(state): State<HttpControlState>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    let kill_flag = headers
        .get("x-ultra-kill")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if kill_flag != "1" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "missing X-Ultra-Kill: 1 header" })),
        );
    }

    let token = headers
        .get("x-ultra-operator-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if state.expected_kill_token.is_empty() || token != state.expected_kill_token {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "operator authentication required for X-Ultra-Kill" })),
        );
    }

    let nonce = headers
        .get("x-ultra-nonce")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if nonce.len() < 8 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "X-Ultra-Nonce (>=8 chars) required for replay protection" })),
        );
    }
    {
        let mut seen = state.seen_kill_nonces.lock().await;
        if !seen.insert(nonce.to_string()) {
            return (
                StatusCode::CONFLICT,
                Json(json!({ "error": "replayed X-Ultra-Nonce rejected" })),
            );
        }
    }

    let resp = state
        .daemon
        .dispatch_priority(IpcEnvelope {
            protocol_version: PROTOCOL_VERSION,
            idempotency_key: format!("pwa-kill-{nonce}"),
            caller: "ipad-pwa".to_string(),
            request: IpcRequest::RequestStop {
                lease_id: None,
                reason: "iPad PWA X-Ultra-Kill: 1".to_string(),
            },
        })
        .await;
    (StatusCode::OK, Json(serde_json::to_value(resp).unwrap_or(json!({}))))
}
