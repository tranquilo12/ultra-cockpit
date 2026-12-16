//! Localhost HTTP surfaces (`127.0.0.1:4010`, `:4011`, `:4012`).
//!
//! - `:4010`: Live token minting surface for `t3code-voice` (single-use, 15m TTL, G7) + SSE
//! - `:4011`: read-only MCP policy proxy. It refuses every tool that changes state.
//! - `:4012`: iPad PWA behind `tailscale serve --https=8443` with SSE. Remote kill is deferred to
//!   Release 4.1, so `POST /api/kill` always answers `501` (`:3773` stays untouched).
//!
//! Loopback HTTP does not authenticate its caller. Every snapshot here is the allowlisted
//! [`ultra_contract::PublicSnapshot`], and no request can change a runtime.

use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{
        Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use tokio_stream::Stream;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;
use tokio_stream::wrappers::WatchStream;
use ultra_contract::{IpcEnvelope, IpcPayload, IpcRequest, PROTOCOL_VERSION, PublicDoctorSummary};

use crate::mcp::{
    MUTATION_DISABLED_MESSAGE, approved_seven_tools, is_allowed_origin, is_mutating_tool,
};
use crate::runtime::DaemonHandle;

const MAX_LIVE_TOKENS: usize = 1_024;
const LIVE_TOKEN_TTL: Duration = Duration::from_secs(900);

/// Single-use, 15-minute TTL Live auth token store (G7 / `:4010`).
#[derive(Default)]
pub struct LiveTokenStore {
    tokens: HashMap<String, Instant>,
    order: VecDeque<(Instant, String)>,
}

impl LiveTokenStore {
    fn evict_expired(&mut self, now: Instant) {
        while let Some((exp, _)) = self.order.front() {
            if now >= *exp || self.order.len() >= MAX_LIVE_TOKENS {
                if let Some((_, old)) = self.order.pop_front() {
                    self.tokens.remove(&old);
                }
            } else {
                break;
            }
        }
    }

    pub fn mint(&mut self) -> (String, u64) {
        let now = Instant::now();
        self.evict_expired(now);
        let exp = now + LIVE_TOKEN_TTL;
        let tok = format!("ultk_{}", uuid::Uuid::new_v4().simple());
        self.tokens.insert(tok.clone(), exp);
        self.order.push_back((exp, tok.clone()));
        (tok, LIVE_TOKEN_TTL.as_secs())
    }

    pub fn consume(&mut self, tok: &str) -> bool {
        let now = Instant::now();
        self.evict_expired(now);
        match self.tokens.remove(tok) {
            Some(exp) => now < exp,
            None => false,
        }
    }
}

#[derive(Clone)]
pub struct HttpControlState {
    pub daemon: DaemonHandle,
    /// Shared operator token that `POST /api/live-token` requires.
    pub expected_kill_token: String,
    pub live_tokens: Arc<Mutex<LiveTokenStore>>,
}

impl HttpControlState {
    pub fn new(daemon: DaemonHandle, expected_kill_token: String) -> Self {
        Self {
            daemon,
            expected_kill_token,
            live_tokens: Arc::new(Mutex::new(LiveTokenStore::default())),
        }
    }
}

/// Build the MCP proxy router for `127.0.0.1:4011`.
pub fn mcp_router(state: HttpControlState) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/mcp", post(mcp_rpc_handler))
        .with_state(state)
}

/// Build the iPad PWA router for `127.0.0.1:4012`. The kill route answers `501` only.
pub fn pwa_router(state: HttpControlState) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/api/snapshot", get(snapshot_handler))
        .route("/api/events", get(events_sse_handler))
        .route("/api/kill", post(kill_handler))
        .with_state(state)
}

/// Build the Live token control router for `127.0.0.1:4010`.
pub fn live_router(state: HttpControlState) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/api/snapshot", get(snapshot_handler))
        .route("/api/events", get(events_sse_handler))
        .route("/api/live-token", post(mint_live_token_handler))
        .route("/api/live-token/consume", post(consume_live_token_handler))
        .with_state(state)
}

async fn health_handler() -> Json<Value> {
    Json(json!({ "ok": true, "protocol_version": PROTOCOL_VERSION }))
}

async fn snapshot_handler(
    State(state): State<HttpControlState>,
    headers: HeaderMap,
) -> Response {
    let bundle = state.daemon.latest_snapshot_bundle();
    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok())
        && inm.trim() == bundle.etag
    {
        return Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, &bundle.etag)
            .body(Body::empty())
            .unwrap_or_else(|_| Response::new(Body::empty()));
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ETAG, &bundle.etag)
        .body(Body::from(bundle.snapshot_json().clone()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn events_sse_handler(
    State(state): State<HttpControlState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.daemon.subscribe_seq();
    let daemon = state.daemon.clone();
    let stream = tokio_stream::StreamExt::map(WatchStream::new(rx), move |seq| {
        let bundle = daemon.latest_snapshot_bundle();
        let data = std::str::from_utf8(bundle.snapshot_json())
            .unwrap_or("{}")
            .to_string();
        Ok(Event::default().id(seq.to_string()).event("snapshot").data(data))
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

async fn mint_live_token_handler(
    State(state): State<HttpControlState>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    let token = headers
        .get("x-ultra-operator-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let token_valid = !state.expected_kill_token.is_empty()
        && bool::from(
            token
                .as_bytes()
                .ct_eq(state.expected_kill_token.as_bytes()),
        );
    if !token_valid {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "operator authentication required" })),
        );
    }
    let mut store = state.live_tokens.lock().await;
    let (minted, ttl_s) = store.mint();
    (
        StatusCode::OK,
        Json(json!({
            "token": minted,
            "ttl_s": ttl_s,
            "single_use": true
        })),
    )
}

async fn consume_live_token_handler(
    State(state): State<HttpControlState>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let tok = body.get("token").and_then(|v| v.as_str()).unwrap_or("");
    let mut store = state.live_tokens.lock().await;
    if store.consume(tok) {
        (StatusCode::OK, Json(json!({ "valid": true, "consumed": true })))
    } else {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "valid": false, "consumed": false })),
        )
    }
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
            let tool_name = body
                .get("params")
                .and_then(|params| params.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            // Refuse before the arguments are read, so that no argument can reach the engine.
            if is_mutating_tool(tool_name) {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32002, "message": MUTATION_DISABLED_MESSAGE }
                    })),
                );
            }
            match tool_name {
                "ultra_lease_status" | "ultra_budget_summary" | "ultra_gate_status" => {
                    let snap = state.daemon.latest_snapshot_bundle().public_snapshot_v4();
                    (
                        StatusCode::OK,
                        Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "snapshot": snap }
                        })),
                    )
                }
                "ultra_doctor_report" => {
                    let resp = state
                        .daemon
                        .dispatch(IpcEnvelope {
                            protocol_version: PROTOCOL_VERSION,
                            idempotency_key: format!("mcp-doc-{}", uuid::Uuid::new_v4()),
                            caller: "mcp-proxy".to_string(),
                            request: IpcRequest::RunDoctor,
                        })
                        .await;
                    let doctor = match resp.payload {
                        IpcPayload::Snapshot(snap) => PublicDoctorSummary::from(&snap.doctor),
                        _ => PublicDoctorSummary::from(&state.daemon.latest_snapshot_arc().doctor),
                    };
                    (
                        StatusCode::OK,
                        Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "doctor": doctor }
                        })),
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

/// Remote kill is deferred to Release 4.1. The answer does not depend on any header or token, so
/// this route cannot be used to probe the operator token or to reach the engine.
async fn kill_handler() -> (StatusCode, Json<Value>) {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "error": "kill_deferred_r4_1",
            "message": "Remote PWA kill is deferred to Release 4.1; use the native HUD or UDS IPC v4."
        })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ultra_domain::AdmissionPolicy;
    use ultra_engine::CockpitEngine;
    use ultra_store::LedgerWriter;

    #[tokio::test]
    async fn live_token_is_single_use_and_operator_gated() {
        let writer = LedgerWriter::open_in_memory(1_797_000_000).unwrap();
        let daemon =
            DaemonHandle::spawn(CockpitEngine::new(writer, AdmissionPolicy::default())).unwrap();
        let state = HttpControlState::new(daemon, "test-token".into());

        let (bad_code, _) = mint_live_token_handler(State(state.clone()), HeaderMap::new()).await;
        assert_eq!(bad_code, StatusCode::UNAUTHORIZED);

        let mut hdrs = HeaderMap::new();
        hdrs.insert("x-ultra-operator-token", "test-token".parse().unwrap());
        let (ok_code, minted) = mint_live_token_handler(State(state.clone()), hdrs).await;
        assert_eq!(ok_code, StatusCode::OK);
        let tok = minted.0["token"].as_str().unwrap().to_string();

        let (c1, r1) =
            consume_live_token_handler(State(state.clone()), Json(json!({ "token": tok }))).await;
        assert_eq!(c1, StatusCode::OK);
        assert_eq!(r1.0["valid"], true);

        // Replay must be rejected.
        let (c2, r2) =
            consume_live_token_handler(State(state), Json(json!({ "token": tok }))).await;
        assert_eq!(c2, StatusCode::UNAUTHORIZED);
        assert_eq!(r2.0["valid"], false);
    }

    fn offline_state() -> HttpControlState {
        let writer = LedgerWriter::open_in_memory(1_797_000_000).unwrap();
        let daemon =
            DaemonHandle::spawn(CockpitEngine::new(writer, AdmissionPolicy::default())).unwrap();
        HttpControlState::new(daemon, "test-token".into())
    }

    async fn call(state: &HttpControlState, tool: &str, arguments: Value) -> (StatusCode, Value) {
        let (code, body) = mcp_rpc_handler(
            State(state.clone()),
            HeaderMap::new(),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": { "name": tool, "arguments": arguments }
            })),
        )
        .await;
        (code, body.0)
    }

    #[tokio::test]
    async fn mcp_lists_seven_tools_and_refuses_each_mutating_tool_before_dispatch() {
        let state = offline_state();
        let (code, tools) = mcp_rpc_handler(
            State(state.clone()),
            HeaderMap::new(),
            Json(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(tools.0["result"]["tools"].as_array().unwrap().len(), 7);

        let seq = state.daemon.latest_snapshot_arc().snapshot_seq;
        let valid_request = json!({
            "idempotency_key": "mcp-test-lease-1", "owner_id": "TPSExperiments",
            "accelerator": "G4", "ttl_s": 600, "job_label": "test"
        });
        for (tool, arguments) in [
            ("ultra_lease_request", valid_request),
            ("ultra_lease_stop", json!({"idempotency_key": "stop-12345", "reason": "test"})),
            ("ultra_manifest_dispatch", json!({"data_tier": 2, "provenance_bits": 1})),
        ] {
            let (code, body) = call(&state, tool, arguments).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "{tool}");
            assert_eq!(body["error"]["code"], -32002, "{tool}");
            assert!(body.get("result").is_none(), "{tool}");
        }
        // No command reached the writer, so it published no new snapshot.
        assert_eq!(state.daemon.latest_snapshot_arc().snapshot_seq, seq);
    }

    #[tokio::test]
    async fn read_only_mcp_tools_answer_with_allowlisted_views() {
        let state = offline_state();
        for tool in [
            "ultra_lease_status",
            "ultra_budget_summary",
            "ultra_gate_status",
        ] {
            let (code, body) = call(&state, tool, json!({})).await;
            assert_eq!(code, StatusCode::OK, "{tool}");
            let snap = &body["result"]["snapshot"];
            let typed: ultra_contract::PublicSnapshot =
                serde_json::from_value(snap.clone()).unwrap();
            assert_eq!(typed.protocol_version, ultra_contract::PROTOCOL_VERSION_V4);
            assert_ne!(typed.daemon_instance_id, 0);
            assert!(!snap.to_string().contains("keychain"), "{tool}");
        }
        let (code, body) = call(&state, "ultra_doctor_report", json!({})).await;
        assert_eq!(code, StatusCode::OK);
        let checks = body["result"]["doctor"]["checks"].as_array().unwrap();
        assert!(checks.iter().all(|c| c.get("detail").is_none()));
    }

    #[tokio::test]
    async fn remote_kill_is_deferred_whatever_the_caller_sends() {
        let (code, body) = kill_handler().await;
        assert_eq!(code, StatusCode::NOT_IMPLEMENTED);
        assert_eq!(body.0["error"], "kill_deferred_r4_1");
    }
}
