//! Private Unix-domain socket IPC server (`0700` dir, `0600` socket, peer UID verification).
//!
//! Two framings, each bounded to 1 MiB:
//! - length-prefixed `postcard` frames (`"UC" + u32_le + payload`)
//! - newline-delimited JSON lines
//!
//! Two protocol versions share the socket:
//! - v4 (`PublicIpcEnvelope`): the trust tier of each request selects the checks. Emergency stops
//!   and reads need only the same user. Other requests need a signed client, and human-gated
//!   requests need the menu bar app and a fresh proof of approval.
//! - v3 (`IpcEnvelope`): read-only compatibility (`Ping`, `GetSnapshot`, `Subscribe`,
//!   `RunDoctor`, `Search`). Write requests are disabled with `v3_write_disabled` now that
//!   `ultra` and `UltraCockpit` speak signed IPC v4. `RunLocalProbes` starts programs and
//!   records gate results, so it is a write request.
//!
//! Plus persistent push `Subscribe { since_seq }` streams driven directly by `ArcSwap` sequence
//! changes.

use std::collections::HashMap;
use std::future::Future;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::{JoinError, JoinSet};
use tracing::{info, warn};
use ultra_contract::{
    IPC_MAGIC, IpcEnvelope, IpcPayload, IpcRequest, IpcResponse, IpcTier, MAX_IPC_FRAME_BYTES,
    PROTOCOL_VERSION, PROTOCOL_VERSION_V4, PublicIpcEnvelope, PublicIpcPayload, PublicIpcRequest,
    PublicIpcResponse, decode_postcard_payload, encode_postcard_frame,
};
use ultra_store::LedgerKind;

use crate::peer_auth::{AuditToken, MacOsPeerVerifier, PeerVerifier, SignedPeer};
use crate::runtime::{DaemonHandle, SnapshotBundle};

/// A proof of approval is valid this long before and after the time that it names.
pub const HUMAN_PROOF_MAX_AGE_S: u64 = 120;
/// How long the daemon remembers the nonce of an accepted proof.
pub const HUMAN_NONCE_TTL: Duration = Duration::from_secs(300);
/// The most nonces that the daemon remembers at one time.
pub const HUMAN_NONCE_CAPACITY: usize = 4_096;
const MAX_NONCE_BYTES: usize = 128;
/// Longest time for one write to a peer while the server shuts down.
const REPLY_GRACE: Duration = Duration::from_secs(2);

// A nonce must stay known for longer than its proof can pass the age check.
const _: () = assert!(HUMAN_NONCE_TTL.as_secs() > 2 * HUMAN_PROOF_MAX_AGE_S);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonceRefusal {
    Replayed,
    /// The cache holds its maximum of live nonces.
    Full,
}

/// Nonces of accepted proofs, in memory. It bounds the work that a flood of proofs causes. The
/// ledger also keeps each nonce, so a restart of the daemon does not open a used proof.
#[derive(Debug)]
pub struct HumanNonceCache {
    /// Nonce to the monotonic time at which the daemon can forget it.
    expires_ns: HashMap<String, u64>,
    ttl_ns: u64,
    capacity: usize,
}

impl HumanNonceCache {
    pub fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            expires_ns: HashMap::new(),
            ttl_ns: u64::try_from(ttl.as_nanos()).unwrap_or(u64::MAX),
            capacity,
        }
    }

    /// Record a nonce. A full cache refuses each new nonce: the removal of a live entry would
    /// permit a replay of its proof.
    pub fn consume(&mut self, nonce: &str, now_ns: u64) -> Result<(), NonceRefusal> {
        if self
            .expires_ns
            .get(nonce)
            .is_some_and(|until| now_ns < *until)
        {
            return Err(NonceRefusal::Replayed);
        }
        if self.expires_ns.len() >= self.capacity {
            self.expires_ns.retain(|_, until| now_ns < *until);
            if self.expires_ns.len() >= self.capacity {
                return Err(NonceRefusal::Full);
            }
        }
        self.expires_ns
            .insert(nonce.to_owned(), now_ns.saturating_add(self.ttl_ns));
        Ok(())
    }
}

impl Default for HumanNonceCache {
    fn default() -> Self {
        Self::new(HUMAN_NONCE_TTL, HUMAN_NONCE_CAPACITY)
    }
}

/// Why the socket server does not pass a v4 request to the daemon.
#[derive(Debug, Clone, Copy)]
struct Refusal {
    code: &'static str,
    message: &'static str,
}

const PEER_NOT_TRUSTED: Refusal = Refusal {
    code: "peer_not_trusted",
    message: "This request needs the signed Ultra Cockpit menu bar app or ultra CLI.",
};
const MENUBAR_REQUIRED: Refusal = Refusal {
    code: "menubar_required",
    message: "This request needs your approval in the Ultra Cockpit menu bar app.",
};
const HUMAN_AUTH_REQUIRED: Refusal = Refusal {
    code: "human_auth_required",
    message: "This request needs a Touch ID or login password approval.",
};
const HUMAN_AUTH_INVALID_NONCE: Refusal = Refusal {
    code: "human_auth_invalid_nonce",
    message: "The approval proof has no usable nonce.",
};
const HUMAN_AUTH_HASH_MISMATCH: Refusal = Refusal {
    code: "human_auth_hash_mismatch",
    message: "The approval proof is for other values than this request.",
};
const HUMAN_AUTH_STALE: Refusal = Refusal {
    code: "human_auth_stale",
    message: "The approval proof is too old or too far in the future. Approve again.",
};
const HUMAN_AUTH_REPLAY: Refusal = Refusal {
    code: "human_auth_replay",
    message: "This approval proof was already used. Approve again.",
};
const HUMAN_AUTH_BUSY: Refusal = Refusal {
    code: "human_auth_busy",
    message: "Too many recent approvals. Wait and then approve again.",
};
const HUMAN_AUTH_UNAVAILABLE: Refusal = Refusal {
    code: "human_auth_unavailable",
    message: "The daemon cannot save the approval now. Approve again.",
};

/// The checks that all connections of one server share.
struct PeerGate {
    verifier: Arc<dyn PeerVerifier>,
    nonces: Mutex<HumanNonceCache>,
}

/// The peer of one connection. `fd` stays open for as long as the connection is handled.
#[derive(Debug, Clone, Copy)]
struct Peer {
    fd: RawFd,
    /// Read before the first byte of the peer. `None` refuses each request that needs a signature.
    accepted: Option<AuditToken>,
}

impl PeerGate {
    /// Apply the checks of the tier. Emergency stops and reads never reach the verifier.
    async fn admit(
        &self,
        envelope: &PublicIpcEnvelope,
        peer: Peer,
        daemon: &DaemonHandle,
    ) -> Result<(), Refusal> {
        match envelope.request.tier() {
            IpcTier::EmergencyStop | IpcTier::ReadOnly => Ok(()),
            IpcTier::SignedClient => self.identify(peer).await.map(|_| ()),
            IpcTier::HumanGated => match self.identify(peer).await? {
                SignedPeer::Menubar => self.accept_proof(envelope, daemon).await,
                SignedPeer::Cli => Err(MENUBAR_REQUIRED),
            },
        }
    }

    /// The signed identity of the peer. The token must still be the one of the accept: a change
    /// means that the peer did `exec`, or that its PID now names another process.
    async fn identify(&self, peer: Peer) -> Result<SignedPeer, Refusal> {
        let token = match (peer.accepted, AuditToken::of_peer(&peer.fd)) {
            (Some(accepted), Ok(current)) if accepted == current => current,
            _ => {
                warn!("IPC peer token is not available or did change");
                return Err(PEER_NOT_TRUSTED);
            }
        };
        let verifier = self.verifier.clone();
        // A signature check can block, and a stop on another connection must not wait for it.
        match tokio::task::spawn_blocking(move || verifier.identify(&token)).await {
            Ok(Ok(signed)) => Ok(signed),
            Ok(Err(error)) => {
                warn!(%error, "IPC peer signature refused");
                Err(PEER_NOT_TRUSTED)
            }
            Err(error) => {
                warn!(%error, "IPC peer signature check did not finish");
                Err(PEER_NOT_TRUSTED)
            }
        }
    }

    /// The proof must name exactly this request, be recent and be new. Only a proof that passes
    /// all other checks uses up its nonce. A nonce that the ledger cannot record is refused.
    async fn accept_proof(
        &self,
        envelope: &PublicIpcEnvelope,
        daemon: &DaemonHandle,
    ) -> Result<(), Refusal> {
        let now = daemon.now();
        let proof = envelope.human_auth.as_ref().ok_or(HUMAN_AUTH_REQUIRED)?;
        if proof.policy_nonce.is_empty() || proof.policy_nonce.len() > MAX_NONCE_BYTES {
            return Err(HUMAN_AUTH_INVALID_NONCE);
        }
        let hash = envelope.request.canonical_request_hash().ok();
        if hash.as_deref() != Some(proof.canonical_request_sha256.as_str()) {
            return Err(HUMAN_AUTH_HASH_MISMATCH);
        }
        if now.wall_s.abs_diff(proof.authenticated_wall_s) > HUMAN_PROOF_MAX_AGE_S {
            return Err(HUMAN_AUTH_STALE);
        }
        self.nonces
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .consume(&proof.policy_nonce, now.monotonic_ns)
            .map_err(|refusal| match refusal {
                NonceRefusal::Replayed => HUMAN_AUTH_REPLAY,
                NonceRefusal::Full => HUMAN_AUTH_BUSY,
            })?;
        match daemon
            .consume_human_nonce(proof.policy_nonce.clone(), HUMAN_NONCE_TTL.as_secs())
            .await
        {
            Ok(true) => Ok(()),
            Ok(false) => Err(HUMAN_AUTH_REPLAY),
            Err(error) => {
                warn!(%error, "approval nonce not saved");
                Err(HUMAN_AUTH_UNAVAILABLE)
            }
        }
    }
}

/// Serve the socket. Signed tiers use the macOS code-signature check.
pub async fn serve_unix_ipc(
    socket_path: &Path,
    daemon: DaemonHandle,
    shutdown: watch::Receiver<bool>,
) -> std::io::Result<()> {
    serve(socket_path, daemon, shutdown, Arc::new(MacOsPeerVerifier)).await
}

/// [`serve_unix_ipc`] with a verifier that a test supplies. A production ledger refuses it.
pub async fn serve_unix_ipc_with_verifier(
    socket_path: &Path,
    daemon: DaemonHandle,
    shutdown: watch::Receiver<bool>,
    verifier: Arc<dyn PeerVerifier>,
) -> std::io::Result<()> {
    if daemon.ledger_kind() != LedgerKind::Simulation {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "a custom peer verifier is permitted only with a simulation ledger",
        ));
    }
    serve(socket_path, daemon, shutdown, verifier).await
}

async fn serve(
    socket_path: &Path,
    daemon: DaemonHandle,
    mut shutdown: watch::Receiver<bool>,
    verifier: Arc<dyn PeerVerifier>,
) -> std::io::Result<()> {
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
    }
    if socket_path.exists() {
        let _ = std::fs::remove_file(socket_path);
    }

    let listener = UnixListener::bind(socket_path)?;
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))?;
    // SAFETY: `getuid()` has no preconditions and returns the current process effective/real UID.
    let expected_uid = unsafe { libc::getuid() };
    info!(path = %socket_path.display(), uid = expected_uid, "UDS IPC listening");
    let gate = Arc::new(PeerGate {
        verifier,
        nonces: Mutex::new(HumanNonceCache::default()),
    });

    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            // Drop each finished task, so that the set holds only open connections.
            Some(ended) = clients.join_next() => note_client_end(ended),
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let d = daemon.clone();
                        let g = gate.clone();
                        let stop = shutdown.clone();
                        clients.spawn(async move {
                            if let Err(e) = handle_client(stream, expected_uid, d, g, stop).await {
                                warn!("IPC client error: {e}");
                            }
                        });
                    }
                    Err(e) => warn!("IPC accept error: {e}"),
                }
            }
        }
    }
    drop(listener);
    let _ = std::fs::remove_file(socket_path);
    // A request that the daemon took runs to its end: it can change what is still open.
    while let Some(ended) = clients.join_next().await {
        note_client_end(ended);
    }
    Ok(())
}

fn note_client_end(ended: Result<(), JoinError>) {
    if let Err(error) = ended {
        warn!(%error, "an IPC client task did not finish");
    }
}

/// Resolves when the server shuts down. A sender that is dropped asks for no shutdown.
async fn stopping(shutdown: &mut watch::Receiver<bool>) {
    if shutdown.wait_for(|stop| *stop).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Write to the peer. In a shutdown, a peer that does not read gets [`REPLY_GRACE`].
async fn unless_stuck(
    shutdown: &mut watch::Receiver<bool>,
    write: impl Future<Output = std::io::Result<()>>,
) -> std::io::Result<()> {
    tokio::select! {
        written = write => written,
        () = async {
            stopping(shutdown).await;
            tokio::time::sleep(REPLY_GRACE).await;
        } => Err(std::io::ErrorKind::TimedOut.into()),
    }
}

fn v3_error(idempotency_key: String, code: &str, message: String) -> IpcResponse {
    IpcResponse {
        protocol_version: PROTOCOL_VERSION,
        ok: false,
        idempotency_key,
        payload: IpcPayload::Error {
            code: code.to_string(),
            message,
        },
    }
}

fn v4_error(idempotency_key: String, code: &str, message: String) -> PublicIpcResponse {
    PublicIpcResponse {
        protocol_version: PROTOCOL_VERSION_V4,
        ok: false,
        idempotency_key,
        payload: PublicIpcPayload::Error {
            code: code.to_string(),
            message,
        },
    }
}

/// One message in the framing of the request.
fn encode<T: Serialize>(message: &T, is_postcard: bool) -> Result<Vec<u8>, String> {
    if is_postcard {
        return encode_postcard_frame(message);
    }
    let mut line = serde_json::to_vec(message).map_err(|e| format!("JSON encode error: {e}"))?;
    line.push(b'\n');
    Ok(line)
}

async fn send<W: AsyncWriteExt + Unpin>(writer: &mut W, frame: &[u8]) -> std::io::Result<()> {
    writer.write_all(frame).await?;
    writer.flush().await
}

/// Send a response. If it does not fit a frame, send an `encode_error` in its place.
async fn reply_v3<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    response: IpcResponse,
    is_postcard: bool,
) -> std::io::Result<()> {
    let frame = encode(&response, is_postcard).or_else(|error| {
        let fallback = v3_error(response.idempotency_key, "encode_error", error);
        encode(&fallback, is_postcard)
    });
    send(writer, &frame.map_err(std::io::Error::other)?).await
}

async fn reply_v4<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    response: PublicIpcResponse,
    is_postcard: bool,
) -> std::io::Result<()> {
    let frame = encode(&response, is_postcard).or_else(|error| {
        let fallback = v4_error(response.idempotency_key, "encode_error", error);
        encode(&fallback, is_postcard)
    });
    send(writer, &frame.map_err(std::io::Error::other)?).await
}

/// A request of one of the two protocol versions.
enum Incoming {
    V3(Box<IpcEnvelope>),
    V4(Box<PublicIpcEnvelope>),
}

impl Incoming {
    /// `protocol_version` is the first field of both envelopes, so in postcard it is the first
    /// byte. Each other version decodes as v3, and the daemon answers `protocol_mismatch`.
    fn from_postcard(payload: &[u8]) -> (bool, Result<Self, String>) {
        let is_v4 = payload.first().copied() == u8::try_from(PROTOCOL_VERSION_V4).ok();
        let decoded = if is_v4 {
            decode_postcard_payload(payload).map(|e| Self::V4(Box::new(e)))
        } else {
            decode_postcard_payload(payload).map(|e| Self::V3(Box::new(e)))
        };
        (is_v4, decoded)
    }

    fn from_json(line: &str) -> (bool, Result<Self, String>) {
        #[derive(Deserialize)]
        struct VersionProbe {
            protocol_version: u32,
        }
        let is_v4 = serde_json::from_str::<VersionProbe>(line)
            .is_ok_and(|probe| probe.protocol_version == PROTOCOL_VERSION_V4);
        let decoded = if is_v4 {
            serde_json::from_str(line).map(|e| Self::V4(Box::new(e)))
        } else {
            serde_json::from_str(line).map(|e| Self::V3(Box::new(e)))
        };
        (is_v4, decoded.map_err(|e| e.to_string()))
    }
}

#[derive(Debug, Clone, Copy)]
enum Wire {
    V3,
    V4,
}

fn snapshot_frame(bundle: &SnapshotBundle, wire: Wire, is_postcard: bool) -> Result<Bytes, String> {
    match wire {
        // The daemon encodes this frame one time for all readers.
        Wire::V3 if is_postcard => Ok(bundle.ipc_snapshot_postcard.clone()),
        Wire::V3 => encode(
            &IpcResponse {
                protocol_version: PROTOCOL_VERSION,
                ok: true,
                idempotency_key: String::new(),
                payload: IpcPayload::Snapshot(bundle.snapshot.clone()),
            },
            is_postcard,
        )
        .map(Bytes::from),
        Wire::V4 => encode(
            &PublicIpcResponse {
                protocol_version: PROTOCOL_VERSION_V4,
                ok: true,
                idempotency_key: String::new(),
                payload: PublicIpcPayload::Snapshot(bundle.snapshot.clone()),
            },
            is_postcard,
        )
        .map(Bytes::from),
    }
}

/// Push each new snapshot until the peer closes the connection.
async fn stream_snapshots<R, W>(
    reader: &mut R,
    writer: &mut W,
    daemon: &DaemonHandle,
    since_seq: u64,
    wire: Wire,
    is_postcard: bool,
    shutdown: &mut watch::Receiver<bool>,
) -> std::io::Result<()>
where
    R: AsyncReadExt + Unpin,
    W: AsyncWriteExt + Unpin,
{
    let mut seq_rx = daemon.subscribe_seq();
    let initial = daemon.latest_snapshot_bundle();
    if initial.snapshot.snapshot_seq > since_seq {
        let frame = snapshot_frame(&initial, wire, is_postcard).map_err(std::io::Error::other)?;
        unless_stuck(shutdown, send(writer, &frame)).await?;
    }
    let mut eof_buf = [0u8; 1];
    loop {
        tokio::select! {
            () = stopping(shutdown) => return Ok(()),
            changed = seq_rx.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                let bundle = daemon.latest_snapshot_bundle();
                let frame = snapshot_frame(&bundle, wire, is_postcard)
                    .map_err(std::io::Error::other)?;
                unless_stuck(shutdown, send(writer, &frame)).await?;
            }
            read_res = reader.read(&mut eof_buf) => {
                match read_res {
                    Ok(0) | Err(_) => return Ok(()),
                    Ok(_) => {}
                }
            }
        }
    }
}

/// What the next bytes of a connection are.
enum Next {
    Closed,
    Blank,
    /// The framing is broken. Send this and close the connection.
    Broken(IpcResponse),
    Request {
        is_postcard: bool,
        is_v4: bool,
        decoded: Result<Incoming, String>,
    },
}

/// Read one request.
async fn read_request<R: AsyncReadExt + Unpin>(reader: &mut BufReader<R>) -> std::io::Result<Next> {
    let buf = reader.fill_buf().await?;
    if buf.is_empty() {
        return Ok(Next::Closed);
    }
    let is_postcard = buf[0] == IPC_MAGIC[0];
    let broken =
        |code: &str, message: &str| Ok(Next::Broken(v3_error(String::new(), code, message.into())));
    let (is_v4, decoded) = if is_postcard {
        let mut hdr = [0u8; 6];
        reader.read_exact(&mut hdr).await?;
        if hdr[0..2] != IPC_MAGIC {
            return broken("bad_frame", "invalid binary IPC magic");
        }
        let len = u32::from_le_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;
        if len == 0 || len > MAX_IPC_FRAME_BYTES {
            return broken("frame_too_large", "binary IPC frame out of bounds");
        }
        let mut payload = vec![0u8; len];
        reader.read_exact(&mut payload).await?;
        Incoming::from_postcard(&payload)
    } else {
        let mut line = String::new();
        let n = reader
            .take(MAX_IPC_FRAME_BYTES as u64)
            .read_line(&mut line)
            .await?;
        if n == 0 {
            return Ok(Next::Closed);
        }
        if line.len() >= MAX_IPC_FRAME_BYTES && !line.ends_with('\n') {
            return broken("frame_too_large", "JSON line exceeds 1 MiB limit");
        }
        if line.trim().is_empty() {
            return Ok(Next::Blank);
        }
        Incoming::from_json(&line)
    };
    Ok(Next::Request {
        is_postcard,
        is_v4,
        decoded,
    })
}

async fn handle_client(
    stream: UnixStream,
    expected_uid: u32,
    daemon: DaemonHandle,
    gate: Arc<PeerGate>,
    mut shutdown: watch::Receiver<bool>,
) -> std::io::Result<()> {
    let cred = stream.peer_cred()?;
    if cred.uid() != expected_uid {
        warn!(
            peer_uid = cred.uid(),
            expected_uid, "rejected IPC peer with mismatched UID"
        );
        return Ok(());
    }
    // A failure here must not close the connection: stops and reads do not need the token.
    let peer = Peer {
        fd: stream.as_raw_fd(),
        accepted: AuditToken::of_peer(&stream).ok(),
    };

    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::with_capacity(64 * 1024, reader);

    loop {
        // A shutdown ends the wait for a request, but not the work on one.
        let next = tokio::select! {
            biased;
            () = stopping(&mut shutdown) => break,
            next = read_request(&mut reader) => next?,
        };
        let (is_postcard, is_v4, decoded) = match next {
            Next::Closed => break,
            Next::Blank => continue,
            Next::Broken(error) => {
                unless_stuck(&mut shutdown, reply_v3(&mut writer, error, false)).await?;
                break;
            }
            Next::Request {
                is_postcard,
                is_v4,
                decoded,
            } => (is_postcard, is_v4, decoded),
        };

        let incoming = match decoded {
            Ok(incoming) => incoming,
            Err(message) => {
                let code = if is_postcard {
                    "bad_postcard"
                } else {
                    "bad_json"
                };
                if is_v4 {
                    let error = v4_error(String::new(), code, message);
                    let reply = reply_v4(&mut writer, error, is_postcard);
                    unless_stuck(&mut shutdown, reply).await?;
                } else {
                    let error = v3_error(String::new(), code, message);
                    let reply = reply_v3(&mut writer, error, is_postcard);
                    unless_stuck(&mut shutdown, reply).await?;
                }
                continue;
            }
        };

        match incoming {
            Incoming::V3(envelope) => {
                if envelope.protocol_version == PROTOCOL_VERSION {
                    if let IpcRequest::Subscribe { since_seq } = envelope.request {
                        return stream_snapshots(
                            &mut reader,
                            &mut writer,
                            &daemon,
                            since_seq,
                            Wire::V3,
                            is_postcard,
                            &mut shutdown,
                        )
                        .await;
                    }
                    // Fast zero-copy path for binary GetSnapshot.
                    if is_postcard && matches!(envelope.request, IpcRequest::GetSnapshot) {
                        let bundle = daemon.latest_snapshot_bundle();
                        let reply = send(&mut writer, &bundle.ipc_snapshot_postcard);
                        unless_stuck(&mut shutdown, reply).await?;
                        continue;
                    }
                    if !is_v3_read_only(&envelope.request) {
                        let error = v3_error(
                            envelope.idempotency_key,
                            "v3_write_disabled",
                            "IPC v3 write requests are disabled. Use signed IPC v4.".into(),
                        );
                        let reply = reply_v3(&mut writer, error, is_postcard);
                        unless_stuck(&mut shutdown, reply).await?;
                        continue;
                    }
                }
                let response = daemon.dispatch(*envelope).await;
                let reply = reply_v3(&mut writer, response, is_postcard);
                unless_stuck(&mut shutdown, reply).await?;
            }
            Incoming::V4(envelope) => {
                if let PublicIpcRequest::Subscribe { since_seq } = envelope.request {
                    return stream_snapshots(
                        &mut reader,
                        &mut writer,
                        &daemon,
                        since_seq,
                        Wire::V4,
                        is_postcard,
                        &mut shutdown,
                    )
                    .await;
                }
                let response = match gate.admit(&envelope, peer, &daemon).await {
                    Ok(()) => daemon.dispatch_v4(*envelope).await,
                    Err(refusal) => v4_error(
                        envelope.idempotency_key,
                        refusal.code,
                        refusal.message.into(),
                    ),
                };
                let reply = reply_v4(&mut writer, response, is_postcard);
                unless_stuck(&mut shutdown, reply).await?;
            }
        }
    }
    Ok(())
}

/// Exhaustive v3 socket allowlist so new `IpcRequest` variants fail closed unless listed.
const fn is_v3_read_only(request: &IpcRequest) -> bool {
    match request {
        IpcRequest::Ping
        | IpcRequest::GetSnapshot
        | IpcRequest::Subscribe { .. }
        | IpcRequest::RunDoctor
        | IpcRequest::Search { .. } => true,
        IpcRequest::RunLocalProbes
        | IpcRequest::RequestLease { .. }
        | IpcRequest::RequestStop { .. }
        | IpcRequest::StopTargets { .. }
        | IpcRequest::ConfirmRelease { .. }
        | IpcRequest::FinalizeSettlement { .. }
        | IpcRequest::ClearReconciliation { .. }
        | IpcRequest::RecordBalanceRefresh { .. }
        | IpcRequest::RecordGate { .. }
        | IpcRequest::TriggerReconcile
        | IpcRequest::SyncTelemetry
        | IpcRequest::SyncTelemetryWait
        | IpcRequest::RecordFlowUsage { .. }
        | IpcRequest::RecordGcpSpend { .. }
        | IpcRequest::RefreshColab
        | IpcRequest::RefreshColabAccount { .. }
        | IpcRequest::UpsertAccount { .. }
        | IpcRequest::SetActiveAgyAccount { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, HumanNonceCache, NonceRefusal};

    const SECOND: u64 = 1_000_000_000;

    #[test]
    fn a_nonce_is_refused_until_its_time_to_live_ends() {
        let mut cache = HumanNonceCache::new(Duration::from_secs(300), 4);
        assert_eq!(cache.consume("a", 0), Ok(()));
        assert_eq!(
            cache.consume("a", 299 * SECOND),
            Err(NonceRefusal::Replayed)
        );
        assert_eq!(cache.consume("a", 300 * SECOND), Ok(()));
    }

    #[test]
    fn a_full_cache_refuses_new_nonces_and_keeps_the_live_ones() {
        let mut cache = HumanNonceCache::new(Duration::from_secs(300), 2);
        assert_eq!(cache.consume("a", 0), Ok(()));
        assert_eq!(cache.consume("b", 100 * SECOND), Ok(()));
        assert_eq!(cache.consume("c", 200 * SECOND), Err(NonceRefusal::Full));
        assert_eq!(
            cache.consume("a", 200 * SECOND),
            Err(NonceRefusal::Replayed)
        );
        // `a` expired, so it gives its place to `c`. `b` stays.
        assert_eq!(cache.consume("c", 300 * SECOND), Ok(()));
        assert_eq!(
            cache.consume("b", 300 * SECOND),
            Err(NonceRefusal::Replayed)
        );
    }
}
