//! A loopback fake of the identity, Colab, Colaboratory, OAuth and Jupyter surfaces.
//!
//! It binds `127.0.0.1:0` and holds synthetic values only. It is for tests and demonstrations;
//! nothing in the provider starts it. Each surface has its own path prefix, so a request that
//! goes to the wrong base URL fails.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::connect_info::{ConnectInfo, Connected};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::serve::{IncomingStream, Listener};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use crate::auth::now_wall_s;
use crate::config::EndpointConfig;
use crate::rfc3339;

pub const CLIENT_ID: &str = "sim-client.apps.example.invalid";
pub const CLIENT_SECRET: &str = "sim-client-secret-7f3a91";
pub const REFRESH_TOKEN: &str = "sim-refresh-token-c44d20";
pub const PROXY_TOKEN: &str = "sim-proxy-token-5be813";
pub const ACCESS_TOKEN_PREFIX: &str = "sim-access-";
pub const QUOTA_PROJECT: &str = "sim-quota-project";

/// A diagnostic report whose listeners are all on loopback.
pub const G4_PASS_REPORT: &str = r#"{"gpu_name":"NVIDIA L4","vram_mb":23034,"ram_mb":54272,"tcp_listeners":[{"proto":"tcp","local_addr":"127.0.0.1","port":8888,"is_loopback":true},{"proto":"tcp6","local_addr":"::1","port":3000,"is_loopback":true}]}"#;
/// A diagnostic report with one listener that other hosts can reach.
pub const G4_FAIL_REPORT: &str = r#"{"gpu_name":"NVIDIA L4","vram_mb":23034,"ram_mb":54272,"tcp_listeners":[{"proto":"tcp","local_addr":"127.0.0.1","port":8888,"is_loopback":true},{"proto":"tcp","local_addr":"0.0.0.0","port":22,"is_loopback":false}]}"#;
/// A G2 signal-probe report verifying SIGSTOP queuing, SIGCONT delivery, checkpoint flush, and cleanup.
pub const G2_PASS_REPORT: &str = r#"{"child_pid":4242,"stopped_state":"T","stayed_stopped_after_sigterm":true,"sigterm_queued_ms":2005,"sigterm_received_after_sigcont":true,"checkpoint_written":true,"checkpoint_cleaned":true,"exit_code":0,"elapsed_ms":2130}"#;
/// A G2 signal-probe report where the child did not write its checkpoint after SIGCONT.
pub const G2_FAIL_REPORT: &str = r#"{"child_pid":4242,"stopped_state":"T","stayed_stopped_after_sigterm":true,"sigterm_queued_ms":2005,"sigterm_received_after_sigcont":false,"checkpoint_written":false,"checkpoint_cleaned":true,"exit_code":2,"elapsed_ms":2130}"#;

const SUBSCRIPTION: &str = include_str!("../fixtures/subscription.json");
const RUNTIME_SPECS: &str = include_str!("../fixtures/runtimespecs.json");

/// The stored OAuth JSON in the form that `google-auth` writes.
pub fn oauth_credential_json() -> String {
    json!({
        "client_id": CLIENT_ID,
        "client_secret": CLIENT_SECRET,
        "refresh_token": REFRESH_TOKEN,
        "token_uri": "https://oauth2.googleapis.com/token",
    })
    .to_string()
}

/// An `authorized_user` Application Default Credentials file.
pub fn adc_credential_json() -> String {
    json!({
        "type": "authorized_user",
        "client_id": CLIENT_ID,
        "client_secret": CLIENT_SECRET,
        "refresh_token": REFRESH_TOKEN,
        "quota_project_id": QUOTA_PROJECT,
    })
    .to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Token,
    UserInfo,
    CcuInfo,
    Subscription,
    RuntimeSpecs,
    ListRuntimes,
    CreateRuntime,
    GetRuntime,
    DeleteRuntime,
    GetOperation,
    WaitOperation,
    ListKernels,
    CreateKernel,
    DeleteKernel,
    KernelChannels,
}

#[derive(Debug, Clone)]
pub enum Fault {
    /// Reply 503 and do nothing.
    Unavailable,
    /// Reply with a Google RPC error and do nothing.
    Refuse {
        status: u16,
        rpc_status: &'static str,
    },
    /// Reply with this status and body and do nothing.
    Reply { status: u16, body: String },
    /// Wait, then handle the request.
    Delay(Duration),
    /// Close the TCP connection and do nothing.
    Disconnect,
    /// Handle the request, then close the TCP connection without a reply.
    LoseReply,
}

/// What the fake kernel does with an execution request.
#[derive(Debug, Clone)]
pub enum KernelScript {
    /// Print this line, split across two stream messages.
    Report(String),
    Raise(&'static str),
    /// Accept the request and never finish.
    Hang,
    /// Close the socket without a reply.
    Disconnect,
    /// Announce a kernel restart.
    Restart,
}

/// One request as the server received it.
#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub route: Option<Route>,
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
    pub received_at: Instant,
}

impl RecordedRequest {
    /// `name` must be lowercase.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

struct Rule {
    route: Route,
    skip: usize,
    remaining: Option<usize>,
    fault: Fault,
}

struct SimState {
    rules: Vec<Rule>,
    requests: Vec<RecordedRequest>,
    subject: String,
    access_tokens: HashMap<String, String>,
    token_serial: u64,
    token_lifetime_s: i64,
    runtimes: BTreeMap<String, Value>,
    operations: HashMap<String, Value>,
    page_size: usize,
    create_immediately: bool,
    delete_reply_empty: bool,
    delete_ignored: bool,
    usage: (f64, f64, u32),
    rate_drift: f64,
    proxy_token_expired: bool,
    /// Fixed `expireTime` of the connection data. `None` is one hour after the host clock.
    proxy_expire_wall_s: Option<i64>,
    /// Image version that a runtime read reports. `None` is `sim-image-1`.
    image_version: Option<String>,
    runtime_versions: HashMap<String, String>,
    echo_requested_version: bool,
    omit_image_version: bool,
    omit_masked_image_version: bool,
    kernels: BTreeSet<String>,
    kernel_serial: u64,
    kernel_script: KernelScript,
    executed_code: Vec<String>,
}

impl Default for SimState {
    fn default() -> Self {
        Self {
            rules: Vec::new(),
            requests: Vec::new(),
            subject: "sim-subject-alpha".into(),
            access_tokens: HashMap::new(),
            token_serial: 0,
            token_lifetime_s: 3600,
            runtimes: BTreeMap::new(),
            operations: HashMap::new(),
            page_size: 100,
            create_immediately: false,
            delete_reply_empty: false,
            delete_ignored: false,
            usage: (742.5019, 0.0, 0),
            rate_drift: 0.0,
            proxy_token_expired: false,
            proxy_expire_wall_s: None,
            image_version: None,
            runtime_versions: HashMap::new(),
            echo_requested_version: false,
            omit_image_version: false,
            omit_masked_image_version: false,
            kernels: BTreeSet::new(),
            kernel_serial: 0,
            kernel_script: KernelScript::Report(G4_PASS_REPORT.into()),
            executed_code: Vec::new(),
        }
    }
}

impl SimState {
    fn take_fault(&mut self, route: Route) -> Option<Fault> {
        for rule in &mut self.rules {
            if rule.route != route || rule.remaining == Some(0) {
                continue;
            }
            if rule.skip > 0 {
                rule.skip -= 1;
                continue;
            }
            if let Some(remaining) = &mut rule.remaining {
                *remaining -= 1;
            }
            return Some(rule.fault.clone());
        }
        None
    }

    fn issue_token(&mut self) -> String {
        self.token_serial += 1;
        let token = format!("{ACCESS_TOKEN_PREFIX}{}", self.token_serial);
        self.access_tokens
            .insert(token.clone(), self.subject.clone());
        token
    }
}

struct Shared {
    state: Mutex<SimState>,
    origin: String,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, SimState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The running fake server. Dropping it stops the server.
pub struct Simulator {
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl Drop for Simulator {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Simulator {
    pub async fn start() -> io::Result<Self> {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            origin,
        });
        let router = Router::new()
            .route("/proxy/api/kernels/{id}/channels", any(channels))
            .fallback(dispatch)
            .layer(from_fn_with_state(shared.clone(), intercept))
            .with_state(shared.clone());
        let service = router.into_make_service_with_connect_info::<KillSwitch>();
        let task = tokio::spawn(async move {
            if let Err(error) = axum::serve(KillableListener(listener), service).await {
                tracing::warn!(%error, "simulator stopped");
            }
        });
        Ok(Self { shared, task })
    }

    /// `http://127.0.0.1:{port}`.
    pub fn origin(&self) -> &str {
        &self.shared.origin
    }

    /// Endpoints that point every surface at this server.
    pub fn config(&self) -> EndpointConfig {
        let origin = &self.shared.origin;
        EndpointConfig {
            identity: format!("{origin}/identity"),
            colab: format!("{origin}/colab"),
            public_api: format!("{origin}/public"),
            oauth: format!("{origin}/oauth"),
            ..EndpointConfig::default()
        }
    }

    /// Apply `fault` to every request on `route`.
    pub fn inject(&self, route: Route, fault: Fault) {
        self.rule(route, 0, None, fault);
    }

    pub fn inject_once(&self, route: Route, fault: Fault) {
        self.rule(route, 0, Some(1), fault);
    }

    /// Let `skip` requests pass, then apply `fault` to all later ones.
    pub fn inject_after(&self, route: Route, skip: usize, fault: Fault) {
        self.rule(route, skip, None, fault);
    }

    fn rule(&self, route: Route, skip: usize, remaining: Option<usize>, fault: Fault) {
        self.shared.state().rules.push(Rule {
            route,
            skip,
            remaining,
            fault,
        });
    }

    pub fn clear_faults(&self) {
        self.shared.state().rules.clear();
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.shared.state().requests.clone()
    }

    pub fn requests_for(&self, route: Route) -> Vec<RecordedRequest> {
        self.shared
            .state()
            .requests
            .iter()
            .filter(|r| r.route == Some(route))
            .cloned()
            .collect()
    }

    /// The account that the next tokens belong to.
    pub fn set_subject(&self, subject: &str) {
        self.shared.state().subject = subject.into();
    }

    pub fn set_token_lifetime_s(&self, seconds: i64) {
        self.shared.state().token_lifetime_s = seconds;
    }

    /// Issue a token without a refresh, as if an earlier process stored it.
    pub fn issue_access_token(&self) -> String {
        self.shared.state().issue_token()
    }

    pub fn revoke_access_tokens(&self) {
        self.shared.state().access_tokens.clear();
    }

    /// Add a runtime that Cockpit did not create. `id` is the part after `runtimes/`.
    pub fn add_runtime(&self, id: &str, variant: &str, accelerator: &str) {
        self.shared.state().runtimes.insert(
            id.into(),
            json!({
                "variant": variant,
                "accelerator": accelerator,
                "shape": "SHAPE_STANDARD",
            }),
        );
    }

    /// Remove a runtime directly to simulate Google Colab reclaiming it without a DELETE call.
    pub fn remove_runtime(&self, name: &str) -> bool {
        let id = name.strip_prefix("runtimes/").unwrap_or(name);
        self.shared.state().runtimes.remove(id).is_some()
    }

    pub fn runtime_names(&self) -> Vec<String> {
        self.shared
            .state()
            .runtimes
            .keys()
            .map(|id| format!("runtimes/{id}"))
            .collect()
    }

    pub fn set_page_size(&self, size: usize) {
        self.shared.state().page_size = size.max(1);
    }

    /// Answer a create with the runtime in place of an operation.
    pub fn set_create_immediately(&self, immediately: bool) {
        self.shared.state().create_immediately = immediately;
    }

    /// End an operation. `Some` is a failure with its RPC code.
    pub fn finish_operation(&self, name: &str, error: Option<(i32, &str)>) {
        let origin = self.shared.origin.clone();
        let mut state = self.shared.state();
        let id = name.rsplit_once("create-").map(|(_, id)| id.to_string());
        let response = id.as_deref().and_then(|id| {
            state.runtimes.get(id).map(|spec| {
                let mut value = runtime_json(&origin, id, spec, true);
                apply_version_mode(&mut value, &state, id, true);
                value
            })
        });
        let value = match error {
            Some((code, message)) => json!({
                "name": name, "done": true, "error": {"code": code, "message": message}
            }),
            None => json!({"name": name, "done": true, "response": response}),
        };
        state.operations.insert(name.into(), value);
    }

    pub fn set_delete_reply_empty(&self, empty: bool) {
        self.shared.state().delete_reply_empty = empty;
    }

    /// Accept each delete and keep the runtime, as a slow stop does.
    pub fn set_delete_ignored(&self, ignored: bool) {
        self.shared.state().delete_ignored = ignored;
    }

    pub fn set_usage(&self, balance_cu: f64, rate_cu_h: f64, assignments: u32) {
        self.shared.state().usage = (balance_cu, rate_cu_h, assignments);
    }

    /// Add this to the rate after each usage read.
    pub fn set_rate_drift(&self, per_read_cu_h: f64) {
        self.shared.state().rate_drift = per_read_cu_h;
    }

    pub fn set_proxy_token_expired(&self, expired: bool) {
        self.shared.state().proxy_token_expired = expired;
    }

    /// Name this end of the proxy token in the connection data. A test with a manual clock needs
    /// a time on that clock.
    pub fn set_proxy_expire_wall_s(&self, wall_s: i64) {
        self.shared.state().proxy_expire_wall_s = Some(wall_s);
    }

    /// Change the image version that a read of a runtime reports.
    pub fn set_image_version(&self, version: &str) {
        self.shared.state().image_version = Some(version.into());
    }

    pub fn omit_image_version(&self, omit: bool) {
        self.shared.state().omit_image_version = omit;
    }

    pub fn omit_masked_image_version(&self, omit: bool) {
        self.shared.state().omit_masked_image_version = omit;
    }

    /// Mirror Google Colab's version semantics: echo a non-empty `version` from `CreateRuntime`,
    /// or omit `version` when `""` (or none) was requested.
    pub fn echo_requested_version(&self, echo: bool) {
        self.shared.state().echo_requested_version = echo;
    }

    pub fn set_kernel_script(&self, script: KernelScript) {
        self.shared.state().kernel_script = script;
    }

    pub fn open_kernels(&self) -> usize {
        self.shared.state().kernels.len()
    }

    /// Code of every execution request that a kernel received.
    pub fn executed_code(&self) -> Vec<String> {
        self.shared.state().executed_code.clone()
    }
}

// --- Connections that can be cut ---------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct KillSwitch(Arc<AtomicBool>);

impl KillSwitch {
    fn cut(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

struct KillableStream {
    stream: TcpStream,
    kill: KillSwitch,
}

impl AsyncRead for KillableStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for KillableStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        // The server drops the connection on this error, so no reply byte leaves.
        if self.kill.0.load(Ordering::SeqCst) {
            return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
        }
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

struct KillableListener(TcpListener);

impl Listener for KillableListener {
    type Io = KillableStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.0.accept().await {
                Ok((stream, address)) => {
                    if let Err(error) = stream.set_nodelay(true) {
                        tracing::debug!(%error, "simulator could not set TCP_NODELAY");
                    }
                    let kill = KillSwitch::default();
                    return (KillableStream { stream, kill }, address);
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

impl Connected<IncomingStream<'_, KillableListener>> for KillSwitch {
    fn connect_info(stream: IncomingStream<'_, KillableListener>) -> Self {
        stream.io().kill.clone()
    }
}

// --- Request handling ---------------------------------------------------------------------------

fn classify(method: &Method, path: &str) -> Option<Route> {
    let get = method == Method::GET;
    let post = method == Method::POST;
    let delete = method == Method::DELETE;
    let child = |prefix: &str| {
        path.strip_prefix(prefix)
            .filter(|rest| !rest.is_empty() && !rest.contains('/'))
    };
    Some(match path {
        "/oauth/token" if post => Route::Token,
        "/identity/v1/userinfo" if get => Route::UserInfo,
        "/colab/tun/m/ccu-info" if get => Route::CcuInfo,
        "/public/v1beta/subscription" if get => Route::Subscription,
        "/public/v1beta/runtimespecs" if get => Route::RuntimeSpecs,
        "/public/v1beta/runtimes" if get => Route::ListRuntimes,
        "/public/v1beta/runtimes" if post => Route::CreateRuntime,
        "/proxy/api/kernels" if get => Route::ListKernels,
        "/proxy/api/kernels" if post => Route::CreateKernel,
        _ if get && child("/public/v1beta/runtimes/").is_some() => Route::GetRuntime,
        _ if delete && child("/public/v1beta/runtimes/").is_some() => Route::DeleteRuntime,
        _ if path.starts_with("/public/v1/operations/") => {
            if post && path.ends_with(":wait") {
                Route::WaitOperation
            } else if get {
                Route::GetOperation
            } else {
                return None;
            }
        }
        _ if delete && child("/proxy/api/kernels/").is_some() => Route::DeleteKernel,
        _ if path.starts_with("/proxy/api/kernels/") && path.ends_with("/channels") => {
            Route::KernelChannels
        }
        _ => return None,
    })
}

async fn intercept(
    State(shared): State<Arc<Shared>>,
    ConnectInfo(kill): ConnectInfo<KillSwitch>,
    request: Request,
    next: Next,
) -> Response {
    let received_at = Instant::now();
    let (parts, body) = request.into_parts();
    let bytes = to_bytes(body, 1 << 20).await.unwrap_or_default();
    let route = classify(&parts.method, parts.uri.path());
    let fault = {
        let mut state = shared.state();
        let mut headers = BTreeMap::new();
        for (name, value) in &parts.headers {
            headers.insert(
                name.as_str().to_string(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            );
        }
        state.requests.push(RecordedRequest {
            route,
            method: parts.method.to_string(),
            path: parts.uri.path().to_string(),
            query: parts.uri.query().unwrap_or_default().to_string(),
            headers,
            body: String::from_utf8_lossy(&bytes).into_owned(),
            received_at,
        });
        route.and_then(|route| state.take_fault(route))
    };
    match &fault {
        Some(Fault::Unavailable) => return rpc(503, "UNAVAILABLE"),
        Some(Fault::Refuse { status, rpc_status }) => return rpc(*status, rpc_status),
        Some(Fault::Reply { status, body }) => {
            return (status_code(*status), body.clone()).into_response();
        }
        Some(Fault::Delay(delay)) => tokio::time::sleep(*delay).await,
        Some(Fault::Disconnect) => {
            kill.cut();
            return StatusCode::OK.into_response();
        }
        Some(Fault::LoseReply) | None => {}
    }
    let response = next
        .run(Request::from_parts(parts, Body::from(bytes)))
        .await;
    if matches!(fault, Some(Fault::LoseReply)) {
        kill.cut();
    }
    response
}

fn status_code(status: u16) -> StatusCode {
    StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

fn reply(status: u16, value: &Value) -> Response {
    (
        status_code(status),
        [(header::CONTENT_TYPE, "application/json")],
        value.to_string(),
    )
        .into_response()
}

fn rpc(status: u16, rpc_status: &str) -> Response {
    let message = format!("synthetic {rpc_status}");
    reply(
        status,
        &json!({"error": {"code": status, "status": rpc_status, "message": message}}),
    )
}

fn runtime_json(origin: &str, id: &str, spec: &Value, with_connection: bool) -> Value {
    let mut runtime = json!({
        "name": format!("runtimes/{id}"),
        "runtimeSpec": spec,
        "version": "sim-image-1",
    });
    if with_connection {
        runtime["connectionInfo"] = json!({
            "url": format!("{origin}/proxy"),
            "token": PROXY_TOKEN,
            "expireTime": rfc3339::format(now_wall_s() + 3600),
            "endpoint": "sim-endpoint",
        });
    }
    runtime
}

fn apply_version_mode(reply: &mut Value, state: &SimState, runtime_id: &str, masked: bool) {
    if state.omit_image_version || (masked && state.omit_masked_image_version) {
        if let Some(obj) = reply.as_object_mut() {
            obj.remove("version");
        }
    } else if let Some(version) = &state.image_version {
        reply["version"] = json!(version);
    } else if state.echo_requested_version {
        match state
            .runtime_versions
            .get(runtime_id)
            .filter(|v| !v.is_empty())
        {
            Some(version) => reply["version"] = json!(version),
            None => {
                if let Some(obj) = reply.as_object_mut() {
                    obj.remove("version");
                }
            }
        }
    }
}

/// Decode `application/x-www-form-urlencoded` text.
fn pairs(text: &str) -> HashMap<String, String> {
    fn decode(part: &str) -> String {
        let bytes = part.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut index = 0;
        while index < bytes.len() {
            let escaped = (bytes[index] == b'%')
                .then(|| part.get(index + 1..index + 3))
                .flatten()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok());
            match escaped {
                Some(byte) => {
                    out.push(byte);
                    index += 3;
                }
                None => {
                    out.push(if bytes[index] == b'+' {
                        b' '
                    } else {
                        bytes[index]
                    });
                    index += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }
    text.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (decode(key), decode(value)))
        .collect()
}

fn text_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// Check the Google bearer token and that only the public API gets a quota project.
fn google_auth(state: &SimState, headers: &HeaderMap, public: bool) -> Result<String, Response> {
    let subject = text_header(headers, "authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
        .and_then(|token| state.access_tokens.get(token))
        .ok_or_else(|| rpc(401, "UNAUTHENTICATED"))?;
    let has_project = headers.contains_key("x-goog-user-project");
    if has_project != public {
        return Err(rpc(400, "WRONG_QUOTA_PROJECT_USE"));
    }
    Ok(subject.clone())
}

/// A runtime refuses a browser origin and never receives the Google token.
fn proxy_auth(state: &SimState, headers: &HeaderMap, token: Option<&str>) -> Result<(), Response> {
    if headers.contains_key(header::ORIGIN) {
        return Err(rpc(403, "PERMISSION_DENIED"));
    }
    if headers.contains_key(header::AUTHORIZATION) {
        return Err(rpc(400, "GOOGLE_TOKEN_SENT_TO_RUNTIME"));
    }
    if state.proxy_token_expired || token != Some(PROXY_TOKEN) {
        return Err(rpc(401, "UNAUTHENTICATED"));
    }
    Ok(())
}

async fn dispatch(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 1 << 20).await.unwrap_or_default();
    let body = String::from_utf8_lossy(&body);
    let path = parts.uri.path();
    let query = pairs(parts.uri.query().unwrap_or_default());
    let Some(route) = classify(&parts.method, path) else {
        return rpc(404, "NOT_FOUND");
    };
    handle(&shared, route, path, &query, &parts.headers, &body).unwrap_or_else(|error| error)
}

fn handle(
    shared: &Shared,
    route: Route,
    path: &str,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
    body: &str,
) -> Result<Response, Response> {
    let origin = shared.origin.as_str();
    let mut state = shared.state();
    let last = path.rsplit('/').next().unwrap_or_default();
    let ok = |value: Value| Ok(reply(200, &value));
    match route {
        Route::Token => {
            if headers.contains_key("x-goog-user-project") {
                return Err(rpc(400, "WRONG_QUOTA_PROJECT_USE"));
            }
            let form = pairs(body);
            let field = |key: &str| form.get(key).map(String::as_str);
            if field("grant_type") != Some("refresh_token")
                || field("client_id") != Some(CLIENT_ID)
                || field("client_secret") != Some(CLIENT_SECRET)
                || field("refresh_token") != Some(REFRESH_TOKEN)
            {
                return Ok(reply(400, &json!({"error": "invalid_grant"})));
            }
            let token = state.issue_token();
            ok(json!({
                "access_token": token,
                "expires_in": state.token_lifetime_s,
                "token_type": "Bearer",
            }))
        }
        Route::UserInfo => {
            let subject = google_auth(&state, headers, false)?;
            ok(json!({"sub": subject, "email": "synthetic@example.invalid"}))
        }
        Route::CcuInfo => {
            google_auth(&state, headers, false)?;
            let (balance, rate, assignments) = state.usage;
            state.usage.1 += state.rate_drift;
            let value = json!({
                "currentBalance": balance,
                "consumptionRateHourly": rate,
                "assignmentsCount": assignments,
            });
            Ok((StatusCode::OK, format!(")]}}'\n{value}")).into_response())
        }
        Route::Subscription => {
            google_auth(&state, headers, true)?;
            Ok((StatusCode::OK, SUBSCRIPTION).into_response())
        }
        Route::RuntimeSpecs => {
            google_auth(&state, headers, true)?;
            Ok((StatusCode::OK, RUNTIME_SPECS).into_response())
        }
        Route::ListRuntimes => {
            google_auth(&state, headers, true)?;
            let start = query
                .get("pageToken")
                .and_then(|t| t.strip_prefix("page-"))
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(0);
            let end = start.saturating_add(state.page_size);
            let masked = query.contains_key("fields");
            let rows: Vec<Value> = state
                .runtimes
                .iter()
                .skip(start)
                .take(state.page_size)
                .map(|(id, spec)| {
                    let mut value = runtime_json(origin, id, spec, !masked);
                    apply_version_mode(&mut value, &state, id, masked);
                    value
                })
                .collect();
            let mut value = json!({});
            if !rows.is_empty() {
                value["runtimes"] = Value::Array(rows);
            }
            if end < state.runtimes.len() {
                value["nextPageToken"] = json!(format!("page-{end}"));
            }
            ok(value)
        }
        Route::CreateRuntime => {
            google_auth(&state, headers, true)?;
            let id = query.get("runtimeId").cloned().unwrap_or_default();
            let parsed = serde_json::from_str::<Value>(body).ok();
            let spec = parsed.as_ref().and_then(|v| v.get("runtimeSpec").cloned());
            let (Some(spec), true, true) = (spec, !id.is_empty(), query.contains_key("requestId"))
            else {
                return Err(rpc(400, "INVALID_ARGUMENT"));
            };
            if state.runtimes.contains_key(&id) {
                return Err(rpc(409, "ALREADY_EXISTS"));
            }
            state.runtimes.insert(id.clone(), spec.clone());
            if let Some(version) = parsed
                .as_ref()
                .and_then(|v| v.get("version").and_then(Value::as_str))
            {
                state
                    .runtime_versions
                    .insert(id.clone(), version.to_string());
            }
            if state.create_immediately {
                let mut value = runtime_json(origin, &id, &spec, true);
                apply_version_mode(&mut value, &state, &id, true);
                return ok(value);
            }
            let name = format!("operations/create-{id}");
            let operation = json!({"name": name, "metadata": {}});
            state.operations.insert(name, operation.clone());
            ok(operation)
        }
        Route::GetRuntime => {
            google_auth(&state, headers, true)?;
            let spec = state
                .runtimes
                .get(last)
                .ok_or_else(|| rpc(404, "NOT_FOUND"))?;
            let masked = query.contains_key("fields");
            let mut reply = runtime_json(origin, last, spec, !masked);
            if let Some(at) = state.proxy_expire_wall_s
                && let Some(connection) = reply.get_mut("connectionInfo")
            {
                connection["expireTime"] = json!(rfc3339::format(at));
            }
            apply_version_mode(&mut reply, &state, last, masked);
            ok(reply)
        }
        Route::DeleteRuntime => {
            google_auth(&state, headers, true)?;
            if !state.runtimes.contains_key(last) {
                return Err(rpc(404, "NOT_FOUND"));
            }
            if !state.delete_ignored {
                state.runtimes.remove(last);
                state.runtime_versions.remove(last);
            }
            ok(if state.delete_reply_empty {
                json!({})
            } else {
                json!({"name": format!("operations/delete-{last}")})
            })
        }
        Route::GetOperation | Route::WaitOperation => {
            google_auth(&state, headers, true)?;
            let name = path
                .strip_prefix("/public/v1/")
                .map(|n| n.trim_end_matches(":wait"))
                .unwrap_or_default();
            let operation = state
                .operations
                .get(name)
                .ok_or_else(|| rpc(404, "NOT_FOUND"))?;
            ok(operation.clone())
        }
        Route::ListKernels => {
            proxy_auth(
                &state,
                headers,
                text_header(headers, "x-colab-runtime-proxy-token"),
            )?;
            let kernels: Vec<Value> = state
                .kernels
                .iter()
                .map(|id| json!({"id": id, "name": "python3"}))
                .collect();
            ok(Value::Array(kernels))
        }
        Route::CreateKernel => {
            proxy_auth(
                &state,
                headers,
                text_header(headers, "x-colab-runtime-proxy-token"),
            )?;
            state.kernel_serial += 1;
            let id = format!("kernel-{}", state.kernel_serial);
            state.kernels.insert(id.clone());
            Ok(reply(201, &json!({"id": id, "name": "python3"})))
        }
        Route::DeleteKernel => {
            proxy_auth(
                &state,
                headers,
                text_header(headers, "x-colab-runtime-proxy-token"),
            )?;
            if state.kernels.remove(last) {
                Ok(StatusCode::NO_CONTENT.into_response())
            } else {
                Err(rpc(404, "NOT_FOUND"))
            }
        }
        // The WebSocket route has its own handler.
        Route::KernelChannels => Err(rpc(400, "INVALID_ARGUMENT")),
    }
}

// --- The fake kernel ----------------------------------------------------------------------------

async fn channels(
    State(shared): State<Arc<Shared>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let script = {
        let state = shared.state();
        let query = pairs(query.as_deref().unwrap_or_default());
        let token = query
            .get("token")
            .or_else(|| query.get("colab-runtime-proxy-token"))
            .map(String::as_str)
            .or_else(|| text_header(&headers, "x-colab-runtime-proxy-token"));
        if let Err(error) = proxy_auth(&state, &headers, token) {
            return error;
        }
        if !state.kernels.contains(&id) {
            return rpc(404, "NOT_FOUND");
        }
        state.kernel_script.clone()
    };
    upgrade.on_upgrade(move |socket| run_kernel(shared, socket, script))
}

fn kernel_message(kind: &str, channel: &str, parent: Option<&str>, content: Value) -> Message {
    let parent = parent.map_or_else(|| json!({}), |id| json!({"msg_id": id}));
    let message = json!({
        "header": {"msg_type": kind},
        "parent_header": parent,
        "metadata": {},
        "content": content,
        "channel": channel,
    });
    Message::Text(message.to_string().into())
}

fn kernel_status(state: &str, parent: Option<&str>) -> Message {
    kernel_message("status", "iopub", parent, json!({"execution_state": state}))
}

async fn run_kernel(shared: Arc<Shared>, mut socket: WebSocket, script: KernelScript) {
    loop {
        let text = match socket.recv().await {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            _ => return,
        };
        let request: Value = serde_json::from_str(&text).unwrap_or_default();
        let field = |pointer: &str| {
            request
                .pointer(pointer)
                .and_then(Value::as_str)
                .unwrap_or_default()
        };
        let id = field("/header/msg_id");
        if field("/header/msg_type") == "kernel_info_request" {
            let messages = [
                kernel_status("busy", Some(id)),
                kernel_message(
                    "kernel_info_reply",
                    "shell",
                    Some(id),
                    json!({"status": "ok", "protocol_version": "5.3"}),
                ),
                kernel_status("idle", Some(id)),
            ];
            for message in messages {
                if socket.send(message).await.is_err() {
                    return;
                }
            }
            continue;
        }
        shared
            .state()
            .executed_code
            .push(field("/content/code").to_string());

        let stream = |text: &str, parent| {
            kernel_message(
                "stream",
                "iopub",
                Some(parent),
                json!({"name": "stdout", "text": text}),
            )
        };
        let done = |outcome: &str| {
            kernel_message(
                "execute_reply",
                "shell",
                Some(id),
                json!({"status": outcome}),
            )
        };

        let mut messages = vec![kernel_status("busy", Some(id))];
        match script {
            KernelScript::Report(line) => {
                let mut middle = line.len() / 2;
                while !line.is_char_boundary(middle) {
                    middle -= 1;
                }
                messages.extend([
                    stream(&line[..middle], id),
                    stream("output of another client\n", "another-request"),
                    // The reply can overtake output, which travels on another channel.
                    done("ok"),
                    stream(&format!("{}\n", &line[middle..]), id),
                    kernel_status("idle", Some(id)),
                ]);
            }
            KernelScript::Raise(ename) => messages.extend([
                kernel_message("error", "iopub", Some(id), json!({"ename": ename})),
                done("error"),
                kernel_status("idle", Some(id)),
            ]),
            KernelScript::Hang => {}
            KernelScript::Disconnect => return,
            KernelScript::Restart => messages.push(kernel_status("restarting", None)),
        }
        for message in messages {
            if socket.send(message).await.is_err() {
                return;
            }
        }
        // Stay open until the client closes.
        while let Some(Ok(_)) = socket.recv().await {}
        return;
    }
}
