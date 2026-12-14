//! Localhost HTTP surfaces (`127.0.0.1:4010`, `:4011`, `:4012`).
//!
//! - `:4010`: Live token minting surface for `t3code-voice` (single-use, 15m TTL, G7) + SSE
//! - `:4011`: MCP policy proxy (`tools/list`, `tools/call` with Origin validation + LeaseGrant check)
//! - `:4012`: Touch-ID `__Host-` iPad PWA behind `tailscale serve --https=8443` with SSE and
//!   replay-protected `X-Ultra-Kill: 1` emergency shutdown (preserving `:3773` completely untouched)

use std::collections::{HashMap, HashSet, VecDeque};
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
use ultra_contract::{IpcEnvelope, IpcPayload, IpcRequest, PROTOCOL_VERSION};
use ultra_domain::{Accelerator, Seconds};

use crate::mcp::{approved_seven_tools, is_allowed_origin, validate_colab_dispatch_policy};
use crate::runtime::DaemonHandle;

const MAX_NONCES: usize = 4_096;
const NONCE_TTL: Duration = Duration::from_secs(900);
const MAX_LIVE_TOKENS: usize = 1_024;
const LIVE_TOKEN_TTL: Duration = Duration::from_secs(900);

#[derive(Default)]
pub struct NonceReplayCache {
    entries: HashSet<String>,
    order: VecDeque<(Instant, String)>,
}

impl NonceReplayCache {
    pub fn check_and_insert(&mut self, nonce: &str) -> bool {
        let now = Instant::now();
        while let Some((ts, _)) = self.order.front() {
            if now.duration_since(*ts) > NONCE_TTL || self.order.len() >= MAX_NONCES {
                if let Some((_, old)) = self.order.pop_front() {
                    self.entries.remove(&old);
                }
            } else {
                break;
            }
        }
        if self.entries.contains(nonce) {
            return false;
        }
        let owned = nonce.to_string();
        self.entries.insert(owned.clone());
        self.order.push_back((now, owned));
        true
    }
}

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
    /// Required shared operator token for authenticated `X-Ultra-Kill: 1` (never relies on header alone!).
    pub expected_kill_token: String,
    pub seen_kill_nonces: Arc<Mutex<NonceReplayCache>>,
    pub live_tokens: Arc<Mutex<LiveTokenStore>>,
}

impl HttpControlState {
    pub fn new(daemon: DaemonHandle, expected_kill_token: String) -> Self {
        Self {
            daemon,
            expected_kill_token,
            seen_kill_nonces: Arc::new(Mutex::new(NonceReplayCache::default())),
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

/// Build the iPad PWA / emergency kill router for `127.0.0.1:4012`.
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
                        IpcPayload::Snapshot(snap) => snap.doctor.clone(),
                        _ => state.daemon.latest_snapshot().doctor,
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
                "ultra_lease_request" => {
                    let idem = args
                        .get("idempotency_key")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let owner_id = args
                        .get("owner_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let acc_str = args
                        .get("accelerator")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let Some(accelerator) = Accelerator::parse(acc_str) else {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32602, "message": format!("invalid accelerator: {acc_str}") }
                            })),
                        );
                    };
                    let ttl_s = args.get("ttl_s").and_then(|v| v.as_u64()).unwrap_or(0);
                    let job_label = args
                        .get("job_label")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let resp = state
                        .daemon
                        .dispatch(IpcEnvelope {
                            protocol_version: PROTOCOL_VERSION,
                            idempotency_key: idem,
                            caller: "mcp-proxy".to_string(),
                            request: IpcRequest::RequestLease {
                                owner_id,
                                accelerator,
                                ttl_s: Seconds(ttl_s),
                                tail_s: None,
                                job_label,
                                replacing_lease_id: None,
                            },
                        })
                        .await;
                    (
                        StatusCode::OK,
                        Json(json!({ "jsonrpc": "2.0", "id": id, "result": resp })),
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
                    let snap = state.daemon.latest_snapshot_arc();
                    let active = snap.active_leases.iter().any(|l| {
                        l.lease_id == lease_id && l.state == ultra_domain::LeaseState::Active
                    });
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
/// `X-Ultra-Kill: 1` alone is NEVER accepted without operator token and nonce!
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
    let token_valid = !state.expected_kill_token.is_empty()
        && bool::from(
            token
                .as_bytes()
                .ct_eq(state.expected_kill_token.as_bytes()),
        );
    if !token_valid {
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
        if !seen.check_and_insert(nonce) {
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
    (
        StatusCode::OK,
        Json(serde_json::to_value(resp).unwrap_or(json!({}))),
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

    #[tokio::test]
    async fn mcp_handler_supports_all_seven_declared_tools() {
        let writer = LedgerWriter::open_in_memory(1_797_000_000).unwrap();
        let daemon =
            DaemonHandle::spawn(CockpitEngine::new(writer, AdmissionPolicy::default())).unwrap();
        let state = HttpControlState::new(daemon, "test-token".into());

        let (code, tools) = mcp_rpc_handler(
            State(state.clone()),
            HeaderMap::new(),
            Json(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(tools.0["result"]["tools"].as_array().unwrap().len(), 7);

        let (code, doc) = mcp_rpc_handler(
            State(state.clone()),
            HeaderMap::new(),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "ultra_doctor_report", "arguments": {} }
            })),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        assert!(doc.0["result"]["doctor"]["checks"].is_array());

        let (code, req) = mcp_rpc_handler(
            State(state),
            HeaderMap::new(),
            Json(json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "ultra_lease_request",
                    "arguments": {
                        "idempotency_key": "mcp-test-lease-1",
                        "owner_id": "TPSExperiments",
                        "accelerator": "G4",
                        "ttl_s": 600,
                        "job_label": "test"
                    }
                }
            })),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(req.0["result"]["ok"], false);
    }
}
