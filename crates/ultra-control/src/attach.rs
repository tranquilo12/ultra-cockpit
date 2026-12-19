//! Loopback HTTP and WebSocket proxy to the Jupyter server of one runtime.
//!
//! Each connection has its own listener on `127.0.0.1` and its own random session path. The
//! upstream URL and the proxy token stay inside the [`JupyterClient`] in daemon memory: the
//! ledger, the views and the replies hold only the loopback address.
//!
//! Two independent rules close a session. Every request and every client data frame first reads
//! the lease from the ledger. A stop or a disconnect also revokes the session, which closes its
//! listener and its open WebSockets.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use subtle::ConstantTimeEq;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;
use tracing::warn;
use ultra_contract::{G3_IDLE_CUTOFF_JOB_LABEL, RuntimeConnectionView};
use ultra_domain::{LeaseState, WorkloadProfile};
use ultra_engine::ClockSample;
use ultra_provider::{
    Attacher, AuthError, ConnectionInfo, JupyterClient, ProviderError, ProxyHttpReply,
    ProxyWebSocket, ProxyWsMessage,
};
use ultra_store::{GATE_POLICY_REV, RuntimeLeaseRecord, StoreError};
use uuid::Uuid;

use crate::mcp::origin_allowed;
use crate::orchestrator::{ProviderRuntime, past_deadline};
use crate::runtime::DaemonHandle;

/// Largest request body and largest WebSocket message from a local client.
const MAX_CLIENT_BYTES: usize = 4 << 20;
/// Connection data with this much time left, or less, is fetched again.
const REFRESH_MARGIN_S: i64 = 120;
/// Longest time for the body of one local request.
const BODY_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest time for the close of both WebSockets.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// Reply headers that can name the upstream host or path.
const UPSTREAM_ADDRESS_HEADERS: [&str; 5] =
    ["location", "content-location", "refresh", "link", "alt-svc"];

/// Why no connection was opened. No variant holds a URL or a token.
#[derive(Debug, Error)]
pub(crate) enum AttachError {
    #[error("Provider access is off.")]
    Disabled,
    #[error("{0}")]
    Rejected(&'static str),
    #[error("The runtime image is not the one that passed G4.")]
    ImageChanged,
    #[error(transparent)]
    Ledger(#[from] StoreError),
    #[error("No provider session: {0}")]
    Session(#[from] AuthError),
    #[error("The runtime connection failed: {0}")]
    Provider(#[from] ProviderError),
    #[error("The local proxy could not start: {0}")]
    Listen(#[from] io::Error),
}

/// The open proxy sessions of one daemon. Dropping the last clone revokes all of them.
#[derive(Clone, Default)]
pub struct AttachProxyRegistry {
    sessions: Arc<Sessions>,
}

/// Sessions by local session ID.
#[derive(Default)]
struct Sessions(Mutex<HashMap<String, Entry>>);

/// A registry that does not keep its sessions alive.
#[derive(Clone)]
pub(crate) struct WeakProxyRegistry(Weak<Sessions>);

impl WeakProxyRegistry {
    /// Close every session of one lease, if the registry still lives.
    pub(crate) fn revoke_lease(&self, lease_id: &str) {
        if let Some(sessions) = self.0.upgrade() {
            AttachProxyRegistry { sessions }.revoke(lease_id, None);
        }
    }
}

struct Entry {
    lease_id: String,
    revoked: watch::Sender<bool>,
}

impl Drop for Sessions {
    fn drop(&mut self) {
        let sessions = self.0.get_mut().unwrap_or_else(PoisonError::into_inner);
        for entry in sessions.values() {
            entry.revoked.send_replace(true);
        }
    }
}

impl AttachProxyRegistry {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.sessions
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Close one session of a lease, or all of them.
    pub(crate) fn revoke(&self, lease_id: &str, connection_id: Option<&str>) {
        self.lock().retain(|id, entry| {
            let hit = entry.lease_id == lease_id && connection_id.is_none_or(|wanted| wanted == id);
            if hit {
                entry.revoked.send_replace(true);
            }
            !hit
        });
    }

    pub(crate) fn downgrade(&self) -> WeakProxyRegistry {
        WeakProxyRegistry(Arc::downgrade(&self.sessions))
    }

    /// Close every session.
    pub(crate) fn revoke_all(&self) {
        for (_, entry) in self.lock().drain() {
            entry.revoked.send_replace(true);
        }
    }

    /// Start a loopback proxy to the runtime of an active lease that passed G4.
    pub(crate) async fn connect(
        &self,
        daemon: &DaemonHandle,
        lease_id: &str,
    ) -> Result<RuntimeConnectionView, AttachError> {
        let provider = daemon.provider().ok_or(AttachError::Disabled)?;
        let (id, wall_s) = (lease_id.to_string(), daemon.now().wall_s);
        let (lease, gate_current) = daemon
            .ledger_read(move |writer| {
                let lease = writer.runtime_lease(&id)?;
                let gate_current = match (&lease.verified_subject_id, &lease.image_version) {
                    (Some(subject), Some(image)) => writer.is_gate_current_v6(
                        &lease.profile_id,
                        "G4",
                        subject,
                        Some(&lease.hardware_key),
                        Some(image),
                        GATE_POLICY_REV,
                        wall_s,
                    )?,
                    _ => false,
                };
                Ok((lease, gate_current))
            })
            .await?;
        if lease.workload == WorkloadProfile::Calibration {
            return Err(AttachError::Rejected(
                "Interactive proxy is disabled during calibration.",
            ));
        }
        if lease.job_label == G3_IDLE_CUTOFF_JOB_LABEL {
            return Err(AttachError::Rejected(
                "Interactive proxy is disabled during the G3 idle-cutoff probe.",
            ));
        }
        if !is_usable(&lease, &daemon.now()) {
            return Err(AttachError::Rejected("The runtime is not active."));
        }
        if lease.runtime_id.is_none() {
            return Err(AttachError::Rejected("The runtime is not identified."));
        }
        if !gate_current {
            return Err(AttachError::Rejected(
                "The runtime has no current G4 pass for its image.",
            ));
        }
        let upstream = match fetch_upstream(daemon, &provider, &lease).await {
            Ok(upstream) => upstream,
            Err(error @ AttachError::ImageChanged) => {
                daemon.invalidate_lease_image(lease.lease_id.clone()).await;
                return Err(error);
            }
            Err(error) => return Err(error),
        };

        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
        let port = listener.local_addr()?.port();
        let session_id = format!("sess-{}", Uuid::new_v4().simple());
        let loopback_url = format!("http://127.0.0.1:{port}/s/{session_id}");
        let (revoke, revoked) = watch::channel(false);
        // Register before the row: a stop that commits after the row must find the session.
        self.lock().insert(
            session_id.clone(),
            Entry {
                lease_id: lease.lease_id.clone(),
                revoked: revoke.clone(),
            },
        );
        let row = (
            lease.lease_id.clone(),
            session_id.clone(),
            loopback_url.clone(),
        );
        let wall_s = daemon.now().wall_s;
        if let Err(error) = daemon
            .ledger(move |writer| writer.open_connection(&row.0, &row.1, &row.2, wall_s))
            .await
        {
            self.revoke(&lease.lease_id, Some(&session_id));
            return Err(error.into());
        }
        // A disconnect or a stop can run between the registration and the row.
        if !self.lock().contains_key(&session_id) {
            let row = (lease.lease_id.clone(), session_id.clone());
            daemon
                .ledger(move |writer| writer.disconnect_connection(&row.0, Some(&row.1), wall_s))
                .await?;
            return Err(AttachError::Rejected(
                "The connection was closed while it opened.",
            ));
        }

        serve(
            listener,
            Arc::new(Session {
                session_id: session_id.clone(),
                lease_id: lease.lease_id,
                daemon: daemon.detached_from_proxies(),
                provider,
                upstream: tokio::sync::Mutex::new(upstream),
                revoke,
                revoked,
            }),
        );
        Ok(RuntimeConnectionView {
            loopback_url,
            local_session_id: session_id,
        })
    }
}

/// True if a request can go to the runtime of this lease.
fn is_usable(lease: &RuntimeLeaseRecord, now: &ClockSample) -> bool {
    !lease.quarantined
        && lease.workload != WorkloadProfile::Calibration
        && lease.state == LeaseState::Active
        && lease.stop_requested_wall_s.is_none()
        && !past_deadline(lease, now.wall_s, now.monotonic_ns)
}

/// The client of one runtime and the end of its token.
struct Upstream {
    client: JupyterClient,
    expire_wall_s: i64,
}

/// Read new connection data for the runtime of `lease` and build its client.
async fn fetch_upstream(
    daemon: &DaemonHandle,
    provider: &ProviderRuntime,
    lease: &RuntimeLeaseRecord,
) -> Result<Upstream, AttachError> {
    let (Some(subject), Some(name)) = (&lease.verified_subject_id, lease.runtime_name()) else {
        return Err(AttachError::Rejected("The runtime is not identified."));
    };
    let account = daemon
        .account(&lease.profile_id)
        .await
        .ok_or(AttachError::Rejected(
            "The account of the lease is unknown.",
        ))?;
    let session = provider.session(&account, Some(subject)).await?;
    let attacher = provider.attacher();
    let connection = match attacher.fetch_connection_info(&session, &name).await {
        Ok(connection) => connection,
        Err(error) => {
            provider.note_error(&lease.profile_id, &error).await;
            return Err(error.into());
        }
    };
    // The read took time, so take the clock of now.
    check_connection(&connection, lease, daemon.now().wall_s)?;
    Ok(Upstream {
        client: attacher.jupyter(&connection)?,
        expire_wall_s: connection.expire_wall_s,
    })
}

/// The reply must name the image that G4 verified, and its token must still be alive. A reply
/// without a version proves nothing about the image.
fn check_connection(
    connection: &ConnectionInfo,
    lease: &RuntimeLeaseRecord,
    now_wall_s: i64,
) -> Result<(), AttachError> {
    let verified = connection
        .runtime_version
        .as_deref()
        .is_some_and(|image| !image.is_empty() && lease.image_version.as_deref() == Some(image));
    if !verified {
        return Err(AttachError::ImageChanged);
    }
    if connection.expire_wall_s <= now_wall_s {
        return Err(AttachError::Rejected(
            "The connection data is already expired.",
        ));
    }
    Ok(())
}

/// What the listener and the sockets of one connection share.
struct Session {
    session_id: String,
    lease_id: String,
    /// This handle does not keep the proxies alive.
    daemon: DaemonHandle,
    provider: Arc<ProviderRuntime>,
    upstream: tokio::sync::Mutex<Upstream>,
    /// Shared with the registry, so that the session can also close itself.
    revoke: watch::Sender<bool>,
    revoked: watch::Receiver<bool>,
}

impl Session {
    /// The path after `/s/{session}`, if the request names this session.
    fn rest<'p>(&self, path: &'p str) -> Option<&'p str> {
        let tail = path.strip_prefix("/s/")?;
        let (id, rest) = tail.split_at(tail.find('/')?);
        bool::from(id.as_bytes().ct_eq(self.session_id.as_bytes())).then_some(rest)
    }

    fn is_revoked(&self) -> bool {
        *self.revoked.borrow() || self.revoked.has_changed().is_err()
    }

    /// Wait until the session is revoked.
    async fn revocation(&self) {
        let mut revoked = self.revoked.clone();
        // An error means that the sender is gone, which also ends the session.
        let _ = revoked.wait_for(|revoked| *revoked).await;
    }

    /// The lease as the ledger holds it now, if a request can go to its runtime.
    async fn live_lease(&self) -> Result<RuntimeLeaseRecord, StatusCode> {
        if self.is_revoked() {
            return Err(StatusCode::FORBIDDEN);
        }
        let id = self.lease_id.clone();
        let lease = self
            .daemon
            .ledger_read(move |writer| writer.runtime_lease(&id))
            .await
            .map_err(|_| StatusCode::FORBIDDEN)?;
        if self.is_revoked() || !is_usable(&lease, &self.daemon.now()) {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(lease)
    }

    /// The client for one forward. The lease read is the last step, after all the waits. A
    /// refresh also reads the lease first, so a stopped lease never causes a provider read.
    async fn ready_client(&self) -> Result<JupyterClient, StatusCode> {
        let (client, expire_wall_s) = {
            // The lock gives one refresh for all the requests that wait.
            let mut upstream = self.upstream.lock().await;
            let left_s = upstream.expire_wall_s - self.daemon.now().wall_s;
            if left_s <= REFRESH_MARGIN_S {
                let lease = self.live_lease().await?;
                match fetch_upstream(&self.daemon, &self.provider, &lease).await {
                    Ok(fresh) => *upstream = fresh,
                    // G4 did not check the runtime that is there now. Close each session of the
                    // lease for good, and let nothing attach before G4 runs again. A later read
                    // that fails must not fall back to an old client.
                    Err(error @ AttachError::ImageChanged) => {
                        warn!(lease_id = %self.lease_id, %error, "connection refused");
                        self.daemon
                            .invalidate_lease_image(self.lease_id.clone())
                            .await;
                        self.revoke.send_replace(true);
                        return Err(StatusCode::FORBIDDEN);
                    }
                    // The old token still works until its end, which the check below sees.
                    Err(error) => {
                        warn!(lease_id = %self.lease_id, %error, "connection refresh failed");
                    }
                }
            }
            (upstream.client.clone(), upstream.expire_wall_s)
        };
        self.live_lease().await?;
        // Each wait above took time: compare the end of the token with the clock of now.
        if expire_wall_s <= self.daemon.now().wall_s {
            return Err(StatusCode::BAD_GATEWAY);
        }
        Ok(client)
    }
}

/// Serve the session until it is revoked.
fn serve(listener: TcpListener, session: Arc<Session>) {
    let mut revoked = session.revoked.clone();
    let router = Router::new().fallback(relay).with_state(session);
    tokio::spawn(async move {
        let stop = async move {
            let _ = revoked.wait_for(|revoked| *revoked).await;
        };
        if let Err(error) = axum::serve(listener, router)
            .with_graceful_shutdown(stop)
            .await
        {
            warn!(%error, "runtime proxy listener failed");
        }
    });
}

async fn relay(
    State(session): State<Arc<Session>>,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    request: Request,
) -> Response {
    let Some(rest) = session.rest(request.uri().path()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    // The runtime refuses a foreign origin, and the forward removes the header. Check it here.
    if !origin_allowed(request.headers()) || session.is_revoked() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let path_and_query = match request.uri().query() {
        Some(query) => format!("{rest}?{query}"),
        None => rest.to_string(),
    };
    let wants_socket = request
        .headers()
        .get(header::UPGRADE)
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket"));
    if !wants_socket {
        return forward(&session, request, &path_and_query).await;
    }
    match upgrade {
        Ok(upgrade) => open_socket(session, upgrade, path_and_query).await,
        Err(rejection) => rejection.into_response(),
    }
}

async fn forward(session: &Session, request: Request, path_and_query: &str) -> Response {
    // A `TRACE` reply repeats the request headers, and with them the proxy token.
    if !matches!(
        *request.method(),
        Method::GET
            | Method::HEAD
            | Method::POST
            | Method::PUT
            | Method::PATCH
            | Method::DELETE
            | Method::OPTIONS
    ) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let (parts, body) = request.into_parts();
    // Read the body first: the lease check must follow a slow upload, not precede it. An upload
    // that does not end must not outlive the session or hold the request for ever.
    let body = tokio::select! {
        biased;
        () = session.revocation() => return StatusCode::FORBIDDEN.into_response(),
        read = tokio::time::timeout(BODY_TIMEOUT, to_bytes(body, MAX_CLIENT_BYTES)) => match read {
            Ok(Ok(body)) => body,
            Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
        },
    };
    let headers = request_headers(&parts.headers);
    let client = match session.ready_client().await {
        Ok(client) => client,
        Err(status) => return status.into_response(),
    };
    // Library logs at debug level can hold the upstream URL.
    let upstream = client
        .forward_http(parts.method, path_and_query, &headers, body.to_vec())
        .with_subscriber(NoSubscriber::default());
    tokio::select! {
        biased;
        () = session.revocation() => StatusCode::FORBIDDEN.into_response(),
        reply = upstream => match reply {
            Ok(reply) => client_response(reply),
            Err(error) => error_status(&error).into_response(),
        },
    }
}

/// The headers that can go upstream. The provider removes credentials and hop-by-hop headers.
/// `Referer` holds the loopback session path, so it stays here.
fn request_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| **name != header::REFERER)
        .filter_map(|(name, value)| Some((name.to_string(), value.to_str().ok()?.to_string())))
        .collect()
}

fn client_response(reply: ProxyHttpReply) -> Response {
    let mut response = Response::new(Body::from(reply.body));
    *response.status_mut() = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::BAD_GATEWAY);
    for (name, value) in reply.headers {
        if UPSTREAM_ADDRESS_HEADERS.contains(&name.as_str()) {
            continue;
        }
        if let (Ok(name), Ok(value)) = (HeaderName::try_from(name), HeaderValue::try_from(value)) {
            response.headers_mut().append(name, value);
        }
    }
    response
}

fn error_status(error: &ProviderError) -> StatusCode {
    match error {
        ProviderError::InvalidArgument(_) => StatusCode::BAD_REQUEST,
        ProviderError::Timeout => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::BAD_GATEWAY,
    }
}

async fn open_socket(
    session: Arc<Session>,
    upgrade: WebSocketUpgrade,
    path_and_query: String,
) -> Response {
    // Refuse before the upgrade, while a status can still say why.
    if let Err(status) = session.ready_client().await {
        return status.into_response();
    }
    upgrade
        .max_message_size(MAX_CLIENT_BYTES)
        .max_frame_size(MAX_CLIENT_BYTES)
        .on_upgrade(move |socket| bridge(session, socket, path_and_query))
}

/// Connect upstream and copy frames until a side closes or the session is revoked.
async fn bridge(session: Arc<Session>, mut client: WebSocket, path_and_query: String) {
    let mut upstream = None;
    // The revocation also interrupts a connect or a send that does not finish.
    tokio::select! {
        biased;
        () = session.revocation() => {}
        () = async {
            let Ok(jupyter) = session.ready_client().await else {
                return;
            };
            match jupyter.connect_websocket(&path_and_query).await {
                Ok(socket) => pump(&session, &mut client, upstream.insert(socket)).await,
                Err(error) => {
                    warn!(lease_id = %session.lease_id, %error, "runtime WebSocket failed");
                }
            }
        } => {}
    }
    // A peer that does not read must not keep this task.
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, async {
        tokio::join!(close_client(client), close_upstream(upstream))
    })
    .await;
}

async fn pump(session: &Session, client: &mut WebSocket, upstream: &mut ProxyWebSocket) {
    loop {
        tokio::select! {
            frame = client.recv() => {
                let Some(Ok(frame)) = frame else {
                    return;
                };
                let frame = upstream_frame(frame);
                // A data frame can run code. It goes only to a live lease.
                if matches!(frame, ProxyWsMessage::Text(_) | ProxyWsMessage::Binary(_))
                    && session.live_lease().await.is_err()
                {
                    return;
                }
                let last = frame == ProxyWsMessage::Close;
                if upstream.send(frame).await.is_err() || last {
                    return;
                }
            }
            frame = upstream.recv() => {
                let Ok(Some(frame)) = frame else {
                    return;
                };
                if frame == ProxyWsMessage::Close
                    || client.send(client_frame(frame)).await.is_err()
                {
                    return;
                }
            }
        }
    }
}

fn upstream_frame(frame: Message) -> ProxyWsMessage {
    match frame {
        Message::Text(text) => ProxyWsMessage::Text(text.as_str().to_string()),
        Message::Binary(bytes) => ProxyWsMessage::Binary(bytes.to_vec()),
        Message::Ping(bytes) => ProxyWsMessage::Ping(bytes.to_vec()),
        Message::Pong(bytes) => ProxyWsMessage::Pong(bytes.to_vec()),
        Message::Close(_) => ProxyWsMessage::Close,
    }
}

fn client_frame(frame: ProxyWsMessage) -> Message {
    match frame {
        ProxyWsMessage::Text(text) => Message::Text(text.into()),
        ProxyWsMessage::Binary(bytes) => Message::Binary(bytes.into()),
        ProxyWsMessage::Ping(bytes) => Message::Ping(bytes.into()),
        ProxyWsMessage::Pong(bytes) => Message::Pong(bytes.into()),
        ProxyWsMessage::Close => Message::Close(None),
    }
}

async fn close_client(mut socket: WebSocket) {
    let _ = socket.send(Message::Close(None)).await;
    // Reading on sends a queued close reply and takes the one from the peer.
    while let Some(Ok(_)) = socket.recv().await {}
}

async fn close_upstream(socket: Option<ProxyWebSocket>) {
    let Some(mut socket) = socket else {
        return;
    };
    let _ = socket.close().await;
    while let Ok(Some(_)) = socket.recv().await {}
}
