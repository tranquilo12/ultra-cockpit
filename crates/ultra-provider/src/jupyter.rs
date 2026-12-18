//! Jupyter kernel calls over HTTP and the default JSON WebSocket protocol.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::{Client, Method, RequestBuilder, StatusCode, Url};
use serde_json::{Value, json};
use tokio::time::MissedTickBehavior;
use tokio_tungstenite::connect_async_with_config;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;
use uuid::Uuid;

use crate::auth::now_wall_s;
use crate::config::{EndpointConfig, secure_url};
use crate::error::ProviderError;
use crate::http::{CLIENT_AGENT, MAX_BODY_BYTES, send};
use crate::rfc3339;
use crate::secret::SecretProxyToken;
use crate::types::ConnectionInfo;

const TOKEN_HEADER: HeaderName = HeaderName::from_static("x-colab-runtime-proxy-token");
const AGENT_HEADER: HeaderName = HeaderName::from_static("x-colab-client-agent");
const TOKEN_QUERY: &str = "colab-runtime-proxy-token";
/// The exception names that an error can carry. The kernel controls the name that it sends, so a
/// name outside this list is replaced.
const KNOWN_EXCEPTIONS: [&str; 14] = [
    "AssertionError",
    "AttributeError",
    "FileNotFoundError",
    "ImportError",
    "KeyError",
    "KeyboardInterrupt",
    "MemoryError",
    "ModuleNotFoundError",
    "OSError",
    "PermissionError",
    "RuntimeError",
    "TimeoutError",
    "TypeError",
    "ValueError",
];

fn exception_name(sent: &str) -> &'static str {
    KNOWN_EXCEPTIONS
        .into_iter()
        .find(|known| *known == sent)
        .unwrap_or("an unlisted exception")
}

/// Most bytes that one execution can send back.
const MAX_EXECUTION_BYTES: usize = 4 * MAX_BODY_BYTES;

/// What one execution printed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecutionOutput {
    pub stdout: String,
    pub stderr: String,
    /// `text/plain` of the last expression, if the code had one.
    pub result: Option<String>,
}

/// A bounded response from the runtime proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyHttpReply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// A frame that can cross the runtime proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyWsMessage {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close,
}

/// A WebSocket that keeps its upstream address and credentials private.
type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

pub struct ProxyWebSocket {
    socket: WsStream,
}

#[derive(Debug, Default)]
struct ReadyState {
    reply: bool,
    idle: bool,
}

#[derive(Debug, Default)]
struct ExecTrace {
    stage: &'static str,
    frames_text: u32,
    frames_binary: u32,
    frames_ping: u32,
    kernel_info_sent: u32,
    saw_kernel_info_reply: bool,
    saw_ready_idle: bool,
    saw_busy: bool,
    saw_execute_input: bool,
    saw_stream: bool,
    saw_execute_reply: bool,
    saw_execute_idle: bool,
    unmatched_parent_msgs: u32,
    colab_requests: u32,
    connect_ms: u64,
    ready_ms: u64,
    execute_ms: u64,
    last_msg_type: &'static str,
}

impl ExecTrace {
    fn new() -> Self {
        Self {
            stage: "init",
            last_msg_type: "none",
            ..Self::default()
        }
    }

    fn record_msg_type(&mut self, msg_type: &str) {
        self.last_msg_type = allowlisted_msg_type(msg_type);
        if msg_type == "colab_request" {
            self.colab_requests = self.colab_requests.saturating_add(1);
        }
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn allowlisted_msg_type(msg_type: &str) -> &'static str {
    match msg_type {
        "status" => "status",
        "stream" => "stream",
        "execute_reply" => "execute_reply",
        "execute_result" => "execute_result",
        "kernel_info_reply" => "kernel_info_reply",
        "display_data" => "display_data",
        "execute_input" => "execute_input",
        "error" => "error",
        "comm_open" => "comm_open",
        "comm_msg" => "comm_msg",
        "comm_close" => "comm_close",
        "colab_request" => "colab_request",
        _ => "other",
    }
}

fn decode_default_ws_binary(bytes: &[u8]) -> Result<Value, ProviderError> {
    const MALFORMED: ProviderError = ProviderError::Malformed("binary kernel message");
    if bytes.first().is_some_and(|b| *b == b'{')
        && let Ok(value) = serde_json::from_slice::<Value>(bytes)
    {
        return Ok(value);
    }
    if bytes.len() < 8 {
        return Err(MALFORMED);
    }
    let nbufs = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let header_end = nbufs
        .checked_add(1)
        .and_then(|count| count.checked_mul(4))
        .ok_or(MALFORMED)?;
    if nbufs < 1 || header_end > bytes.len() {
        return Err(MALFORMED);
    }
    let mut offsets = Vec::with_capacity(nbufs);
    for i in 0..nbufs {
        let start = 4 * (i + 1);
        let offset = u32::from_be_bytes([
            bytes[start],
            bytes[start + 1],
            bytes[start + 2],
            bytes[start + 3],
        ]) as usize;
        offsets.push(offset);
    }
    let json_start = offsets[0];
    let json_end = offsets.get(1).copied().unwrap_or(bytes.len());
    let ordered = offsets.windows(2).all(|w| w[0] <= w[1]);
    let trailing_ok = offsets.last().is_some_and(|&off| off <= bytes.len());
    if json_start < header_end || !ordered || !trailing_ok {
        return Err(MALFORMED);
    }
    serde_json::from_slice(&bytes[json_start..json_end]).map_err(|_| MALFORMED)
}

async fn process_ws_frame(
    socket: &mut WsStream,
    frame: Option<Result<Message, WsError>>,
    received: &mut usize,
    trace: &mut ExecTrace,
) -> Result<Option<Value>, ProviderError> {
    let message = frame
        .ok_or(ProviderError::WebSocket)?
        .map_err(|e| ws_error(&e))?;
    match message {
        Message::Text(text) => {
            trace.frames_text = trace.frames_text.saturating_add(1);
            *received = received.saturating_add(text.len());
            if *received > MAX_EXECUTION_BYTES {
                return Err(ProviderError::BodyTooLarge);
            }
            let parsed = serde_json::from_str(&text)
                .map_err(|_| ProviderError::Malformed("kernel message"))?;
            Ok(Some(parsed))
        }
        Message::Binary(bytes) => {
            trace.frames_binary = trace.frames_binary.saturating_add(1);
            *received = received.saturating_add(bytes.len());
            if *received > MAX_EXECUTION_BYTES {
                return Err(ProviderError::BodyTooLarge);
            }
            decode_default_ws_binary(&bytes).map(Some)
        }
        Message::Ping(payload) => {
            trace.frames_ping = trace.frames_ping.saturating_add(1);
            socket
                .send(Message::Pong(payload))
                .await
                .map_err(|e| ws_error(&e))?;
            Ok(None)
        }
        Message::Close(_) => Err(ProviderError::WebSocket),
        Message::Pong(_) | Message::Frame(_) => Ok(None),
    }
}

impl ProxyWebSocket {
    /// Connect to a local proxy for an offline client.
    pub async fn connect_loopback(ws_url: &str) -> Result<Self, ProviderError> {
        let url = Url::parse(ws_url).map_err(|_| ProviderError::InvalidArgument("loopback URL"))?;
        if !ws_url.starts_with("ws://127.0.0.1:")
            || url.scheme() != "ws"
            || url.host_str() != Some("127.0.0.1")
            || url.port().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(ProviderError::InvalidArgument("loopback URL"));
        }
        let (socket, _) = tokio_tungstenite::connect_async(url.as_str())
            .await
            .map_err(|e| ws_error(&e))?;
        Ok(Self { socket })
    }

    /// Send a frame.
    pub async fn send(&mut self, msg: ProxyWsMessage) -> Result<(), ProviderError> {
        let frame = match msg {
            ProxyWsMessage::Text(text) => Message::Text(text.into()),
            ProxyWsMessage::Binary(bytes) => Message::Binary(bytes.into()),
            ProxyWsMessage::Ping(bytes) => Message::Ping(bytes.into()),
            ProxyWsMessage::Pong(bytes) => Message::Pong(bytes.into()),
            ProxyWsMessage::Close => Message::Close(None),
        };
        self.socket.send(frame).await.map_err(|e| ws_error(&e))
    }

    /// Receive the next frame.
    pub async fn recv(&mut self) -> Result<Option<ProxyWsMessage>, ProviderError> {
        loop {
            let Some(frame) = self.socket.next().await else {
                return Ok(None);
            };
            match frame.map_err(|e| ws_error(&e))? {
                Message::Text(text) => return Ok(Some(ProxyWsMessage::Text(text.to_string()))),
                Message::Binary(bytes) => return Ok(Some(ProxyWsMessage::Binary(bytes.to_vec()))),
                Message::Ping(bytes) => return Ok(Some(ProxyWsMessage::Ping(bytes.to_vec()))),
                Message::Pong(bytes) => return Ok(Some(ProxyWsMessage::Pong(bytes.to_vec()))),
                Message::Close(_) => return Ok(Some(ProxyWsMessage::Close)),
                Message::Frame(_) => continue,
            }
        }
    }

    /// Close the connection.
    pub async fn close(&mut self) -> Result<(), ProviderError> {
        self.socket.close(None).await.map_err(|e| ws_error(&e))
    }
}

fn unsafe_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "origin"
            | "authorization"
            | "proxy-authorization"
            | "proxy-authenticate"
            | "cookie"
            | "set-cookie"
            | "x-colab-runtime-proxy-token"
            | "x-colab-client-agent"
            | "connection"
            | "keep-alive"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
    )
}

/// The Jupyter server of one runtime. Only an attacher creates it.
#[derive(Debug, Clone)]
pub struct JupyterClient {
    http: Client,
    base: Url,
    token: SecretProxyToken,
    request_timeout: Duration,
    create_kernel_timeout: Duration,
    /// Limit for best-effort WebSocket close.
    step_timeout: Duration,
}

impl JupyterClient {
    pub(crate) fn new(
        http: Client,
        connection: &ConnectionInfo,
        config: &EndpointConfig,
    ) -> Result<Self, ProviderError> {
        let mut base = secure_url(&connection.url)?;
        base.set_query(None);
        base.set_fragment(None);
        Ok(Self {
            http,
            base,
            token: connection.token.clone(),
            request_timeout: config.request_timeout(),
            create_kernel_timeout: config.proxy_request_timeout(),
            step_timeout: config.connect_timeout(),
        })
    }

    fn url(&self, path: &str) -> Url {
        let mut url = self.base.clone();
        url.set_path(&format!("{}{path}", self.base.path().trim_end_matches('/')));
        url
    }

    fn token_header(&self) -> Result<HeaderValue, ProviderError> {
        let mut value = HeaderValue::from_str(self.token.expose())
            .map_err(|_| ProviderError::Malformed("proxy token"))?;
        // Sensitive values do not appear in the debug output of the HTTP libraries.
        value.set_sensitive(true);
        Ok(value)
    }

    fn request(&self, method: Method, path: &str) -> Result<RequestBuilder, ProviderError> {
        Ok(self
            .http
            .request(method, self.url(path))
            .header(TOKEN_HEADER, self.token_header()?)
            .header(AGENT_HEADER, CLIENT_AGENT))
    }

    fn proxy_url(&self, path_and_query: &str) -> Result<Url, ProviderError> {
        let bad = || ProviderError::InvalidArgument("proxy path");
        if !path_and_query.starts_with('/')
            || path_and_query.starts_with("//")
            || path_and_query.contains("://")
            || path_and_query.contains(['@', '#', '\\', '\r', '\n'])
            || path_and_query.chars().any(char::is_control)
        {
            return Err(bad());
        }
        let path = path_and_query.split('?').next().ok_or_else(bad)?;
        let lower = path.to_ascii_lowercase();
        if path.split('/').any(|part| part == "." || part == "..")
            || ["%2e", "%2f", "%5c", "%25", "%40"]
                .iter()
                .any(|v| lower.contains(v))
            || path_and_query.to_ascii_lowercase().contains("%0d")
            || path_and_query.to_ascii_lowercase().contains("%0a")
        {
            return Err(bad());
        }
        let mut root = self.base.clone();
        root.set_query(None);
        root.set_fragment(None);
        let joined = format!("{}{}", root.as_str().trim_end_matches('/'), path_and_query);
        let url = Url::parse(&joined).map_err(|_| bad())?;
        if url.origin() != self.base.origin() {
            return Err(bad());
        }
        Ok(url)
    }

    /// Forward an HTTP request without exposing the runtime credential.
    pub async fn forward_http(
        &self,
        method: Method,
        path_and_query: &str,
        headers: &[(String, String)],
        body: Vec<u8>,
    ) -> Result<ProxyHttpReply, ProviderError> {
        let url = self.proxy_url(path_and_query)?;
        let connection_headers: Vec<String> = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("connection"))
            .flat_map(|(_, value)| value.split(',').map(|s| s.trim().to_ascii_lowercase()))
            .collect();
        let mut request = self.http.request(method, url);
        for (name, value) in headers {
            if unsafe_header(name) || connection_headers.contains(&name.to_ascii_lowercase()) {
                continue;
            }
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| ProviderError::InvalidArgument("header"))?;
            let value = HeaderValue::from_str(value)
                .map_err(|_| ProviderError::InvalidArgument("header"))?;
            request = request.header(name, value);
        }
        let mut response = request
            .header(TOKEN_HEADER, self.token_header()?)
            .header(AGENT_HEADER, CLIENT_AGENT)
            .body(body)
            .send()
            .await
            .map_err(|_| ProviderError::Transport)?;
        let status = response.status().as_u16();
        let connection_headers: Vec<String> = response
            .headers()
            .get_all("connection")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(',').map(|s| s.trim().to_ascii_lowercase()))
            .collect();
        let headers = response
            .headers()
            .iter()
            .filter_map(|(name, value)| {
                if unsafe_header(name.as_str())
                    || connection_headers.contains(&name.as_str().to_ascii_lowercase())
                {
                    return None;
                }
                value
                    .to_str()
                    .ok()
                    .map(|v| (name.to_string(), v.to_string()))
            })
            .collect();
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| ProviderError::Transport)?
        {
            if body.len().saturating_add(chunk.len()) > MAX_EXECUTION_BYTES {
                return Err(ProviderError::BodyTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(ProxyHttpReply {
            status,
            headers,
            body,
        })
    }

    /// Open a WebSocket without exposing the runtime credential.
    pub async fn connect_websocket(
        &self,
        path_and_query: &str,
    ) -> Result<ProxyWebSocket, ProviderError> {
        let mut url = self.proxy_url(path_and_query)?;
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(name, _)| name != TOKEN_QUERY)
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        url.set_query(None);
        {
            let mut query = url.query_pairs_mut();
            for (name, value) in pairs {
                query.append_pair(&name, &value);
            }
            query.append_pair(TOKEN_QUERY, self.token.expose());
        }
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme)
            .map_err(|()| ProviderError::WebSocket)?;
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|_| ProviderError::WebSocket)?;
        request
            .headers_mut()
            .insert(TOKEN_HEADER, self.token_header()?);
        request
            .headers_mut()
            .insert(AGENT_HEADER, HeaderValue::from_static(CLIENT_AGENT));
        let limits = WebSocketConfig::default()
            .max_message_size(Some(MAX_BODY_BYTES))
            .max_frame_size(Some(MAX_BODY_BYTES));
        let connect = connect_async_with_config(request, Some(limits), true)
            .with_subscriber(NoSubscriber::default());
        let (socket, _) = tokio::time::timeout(self.request_timeout, connect)
            .await
            .map_err(|_| ProviderError::Timeout)?
            .map_err(|e| ws_error(&e))?;
        Ok(ProxyWebSocket { socket })
    }

    /// Read-only check that the runtime's Jupyter proxy is accepting authenticated requests.
    ///
    /// Uses `GET /api/kernels` (non-mutating; creates no kernel) so cold-booting pinned runtimes
    /// can warm up without leaking kernels.
    pub async fn check_ready(&self) -> Result<(), ProviderError> {
        let request = self
            .request(Method::GET, "/api/kernels")?
            .timeout(self.request_timeout);
        let body = send(request).await?.success_body()?;
        serde_json::from_slice::<Value>(&body)
            .ok()
            .filter(Value::is_array)
            .ok_or(ProviderError::Malformed("kernel list"))?;
        Ok(())
    }

    /// Start a Python kernel and return its ID.
    pub async fn create_kernel(&self) -> Result<String, ProviderError> {
        let request = self
            .request(Method::POST, "/api/kernels")?
            .timeout(self.create_kernel_timeout)
            .json(&json!({ "name": "python3" }));
        let body = send(request).await?.success_body()?;
        serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|v| v.get("id")?.as_str().map(str::to_string))
            .filter(|id| kernel_id(id).is_ok())
            .ok_or(ProviderError::Malformed("kernel reply"))
    }

    /// Delete a kernel. A kernel that is already gone is a success.
    pub async fn delete_kernel(&self, id: &str) -> Result<(), ProviderError> {
        let path = format!("/api/kernels/{}", kernel_id(id)?);
        let request = self
            .request(Method::DELETE, &path)?
            .timeout(self.request_timeout);
        let reply = send(request).await?;
        if reply.status.is_success() || reply.status == StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(reply.error())
        }
    }

    /// Run `code` once and collect its output until the kernel is idle again.
    pub async fn execute(
        &self,
        id: &str,
        code: &str,
        timeout: Duration,
    ) -> Result<ExecutionOutput, ProviderError> {
        let id = kernel_id(id)?;
        let mut trace = ExecTrace::new();
        let outcome = match tokio::time::timeout(
            timeout,
            self.execute_without_limit(id, code, &mut trace),
        )
        .await
        {
            Ok(inner) => inner,
            Err(_) => Err(ProviderError::Timeout),
        };
        match outcome {
            Ok((mut socket, output)) => {
                trace.stage = "close";
                // The result is complete. Best-effort bounded close runs outside execution timeout.
                let _ = tokio::time::timeout(self.step_timeout, socket.close(None)).await;
                tracing::info!(
                    stage = trace.stage,
                    frames_text = trace.frames_text,
                    frames_binary = trace.frames_binary,
                    frames_ping = trace.frames_ping,
                    kernel_info_sent = trace.kernel_info_sent,
                    saw_kernel_info_reply = trace.saw_kernel_info_reply,
                    saw_ready_idle = trace.saw_ready_idle,
                    saw_busy = trace.saw_busy,
                    saw_execute_input = trace.saw_execute_input,
                    saw_stream = trace.saw_stream,
                    saw_execute_reply = trace.saw_execute_reply,
                    saw_execute_idle = trace.saw_execute_idle,
                    unmatched_parent_msgs = trace.unmatched_parent_msgs,
                    colab_requests = trace.colab_requests,
                    connect_ms = trace.connect_ms,
                    ready_ms = trace.ready_ms,
                    execute_ms = trace.execute_ms,
                    last_msg_type = trace.last_msg_type,
                    "jupyter execution succeeded"
                );
                Ok(output)
            }
            Err(error) => {
                tracing::warn!(
                    stage = trace.stage,
                    frames_text = trace.frames_text,
                    frames_binary = trace.frames_binary,
                    frames_ping = trace.frames_ping,
                    kernel_info_sent = trace.kernel_info_sent,
                    saw_kernel_info_reply = trace.saw_kernel_info_reply,
                    saw_ready_idle = trace.saw_ready_idle,
                    saw_busy = trace.saw_busy,
                    saw_execute_input = trace.saw_execute_input,
                    saw_stream = trace.saw_stream,
                    saw_execute_reply = trace.saw_execute_reply,
                    saw_execute_idle = trace.saw_execute_idle,
                    unmatched_parent_msgs = trace.unmatched_parent_msgs,
                    colab_requests = trace.colab_requests,
                    connect_ms = trace.connect_ms,
                    ready_ms = trace.ready_ms,
                    execute_ms = trace.execute_ms,
                    last_msg_type = trace.last_msg_type,
                    %error,
                    "jupyter execution failed"
                );
                Err(error)
            }
        }
    }

    async fn execute_without_limit(
        &self,
        id: &str,
        code: &str,
        trace: &mut ExecTrace,
    ) -> Result<(WsStream, ExecutionOutput), ProviderError> {
        enum ReadyEvent {
            Tick,
            Frame(Option<Result<Message, WsError>>),
        }

        trace.stage = "connect";
        let connect_started = Instant::now();
        let session_id = Uuid::new_v4().simple().to_string();
        let mut url = self.url(&format!("/api/kernels/{id}/channels"));
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme)
            .map_err(|()| ProviderError::WebSocket)?;
        // Direct execution matches `jupyter_kernel_client` query params (`session_id` + `token`).
        url.query_pairs_mut()
            .append_pair("session_id", &session_id)
            .append_pair("token", self.token.expose());

        // The request has no `Origin` header. The runtime refuses a cross-origin upgrade.
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|_| ProviderError::WebSocket)?;
        request
            .headers_mut()
            .insert(TOKEN_HEADER, self.token_header()?);
        request
            .headers_mut()
            .insert(AGENT_HEADER, HeaderValue::from_static(CLIENT_AGENT));
        let limits = WebSocketConfig::default()
            .max_message_size(Some(MAX_BODY_BYTES))
            .max_frame_size(Some(MAX_BODY_BYTES));
        // `tungstenite` logs the whole upgrade request, which holds the token, at trace level.
        let connect = connect_async_with_config(request, Some(limits), true)
            .with_subscriber(NoSubscriber::default());
        let (mut socket, _) = tokio::time::timeout(self.request_timeout, connect)
            .await
            .map_err(|_| ProviderError::Timeout)?
            .map_err(|e| ws_error(&e))?;
        trace.connect_ms = elapsed_ms(connect_started);

        let mut received = 0usize;
        trace.stage = "kernel_ready";
        let ready_started = Instant::now();
        let mut ready_states: HashMap<String, ReadyState> = HashMap::new();
        let mut ticker = tokio::time::interval(Duration::from_secs(1));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        while !ready_states.values().any(|s| s.reply && s.idle) {
            let event = tokio::select! {
                _ = ticker.tick() => ReadyEvent::Tick,
                frame = socket.next() => ReadyEvent::Frame(frame),
            };
            match event {
                ReadyEvent::Tick => {
                    let ki_id = Uuid::new_v4().simple().to_string();
                    let ki_req = kernel_info_request(&ki_id, &session_id);
                    ready_states.insert(ki_id, ReadyState::default());
                    trace.kernel_info_sent = trace.kernel_info_sent.saturating_add(1);
                    socket
                        .send(Message::text(ki_req.to_string()))
                        .await
                        .map_err(|e| ws_error(&e))?;
                }
                ReadyEvent::Frame(frame) => {
                    let Some(message) =
                        process_ws_frame(&mut socket, frame, &mut received, trace).await?
                    else {
                        continue;
                    };
                    let text = |pointer: &str| message.pointer(pointer).and_then(Value::as_str);
                    let channel = text("/channel").unwrap_or_default();
                    let kind = text("/header/msg_type")
                        .or_else(|| text("/msg_type"))
                        .unwrap_or_default();
                    trace.record_msg_type(kind);
                    let state = text("/content/execution_state");
                    if channel == "iopub"
                        && kind == "status"
                        && matches!(state, Some("dead" | "restarting"))
                    {
                        return Err(ProviderError::Kernel {
                            ename: "a kernel restart",
                        });
                    }
                    let Some(entry) = text("/parent_header/msg_id")
                        .and_then(|parent| ready_states.get_mut(parent))
                    else {
                        trace.unmatched_parent_msgs = trace.unmatched_parent_msgs.saturating_add(1);
                        continue;
                    };
                    match (channel, kind) {
                        ("shell", "kernel_info_reply") => {
                            if text("/content/status") == Some("error") {
                                return Err(ProviderError::Kernel {
                                    ename: "a failed execution",
                                });
                            }
                            entry.reply = true;
                            trace.saw_kernel_info_reply = true;
                        }
                        ("iopub", "status") if state == Some("busy") => {
                            trace.saw_busy = true;
                        }
                        ("iopub", "status") if state == Some("idle") => {
                            entry.idle = true;
                            trace.saw_ready_idle = true;
                        }
                        _ => {}
                    }
                }
            }
        }
        trace.ready_ms = elapsed_ms(ready_started);

        trace.stage = "send_execute";
        let exec_started = Instant::now();
        let message_id = Uuid::new_v4().simple().to_string();
        let execute = execute_request(&message_id, &session_id, code);
        socket
            .send(Message::text(execute.to_string()))
            .await
            .map_err(|e| ws_error(&e))?;

        trace.stage = "await_execute";
        let mut collector = Collector::default();
        while !collector.finished() {
            let message = loop {
                let frame = socket.next().await;
                if let Some(msg) =
                    process_ws_frame(&mut socket, frame, &mut received, trace).await?
                {
                    break msg;
                }
            };
            collector.accept(&message, &message_id, trace)?;
        }
        trace.execute_ms = elapsed_ms(exec_started);
        collector.into_output().map(|output| (socket, output))
    }
}

fn kernel_id(id: &str) -> Result<&str, ProviderError> {
    let valid =
        (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    valid
        .then_some(id)
        .ok_or(ProviderError::InvalidArgument("kernel ID"))
}

/// The raw error can hold the URL with the token, so only its class leaves this function.
fn ws_error(error: &WsError) -> ProviderError {
    match error {
        WsError::Http(response) if response.status().as_u16() == 401 => ProviderError::Unauthorized,
        WsError::Http(response) => ProviderError::Status {
            status: response.status().as_u16(),
            rpc_status: None,
        },
        WsError::Capacity(_) => ProviderError::BodyTooLarge,
        _ => ProviderError::WebSocket,
    }
}

fn shell_message(msg_type: &str, msg_id: &str, session_id: &str, content: Value) -> Value {
    json!({
        "header": {
            "msg_id": msg_id,
            "msg_type": msg_type,
            "username": CLIENT_AGENT,
            "session": session_id,
            "date": rfc3339::format(now_wall_s()),
            "version": "5.3",
        },
        "msg_id": msg_id,
        "msg_type": msg_type,
        "parent_header": {},
        "metadata": {},
        "content": content,
        "channel": "shell",
    })
}

fn kernel_info_request(message_id: &str, session_id: &str) -> Value {
    shell_message("kernel_info_request", message_id, session_id, json!({}))
}

fn execute_request(message_id: &str, session_id: &str, code: &str) -> Value {
    shell_message(
        "execute_request",
        message_id,
        session_id,
        json!({
            "code": code,
            "silent": false,
            "store_history": false,
            "user_expressions": {},
            "allow_stdin": false,
            "stop_on_error": true,
        }),
    )
}

/// Output of one execution. The reply and the idle status travel on separate channels, so
/// output can arrive after the reply. The execution ends when both arrived.
#[derive(Default)]
struct Collector {
    output: ExecutionOutput,
    error: Option<&'static str>,
    reply_status: Option<String>,
    idle: bool,
}

impl Collector {
    fn finished(&self) -> bool {
        self.idle && self.reply_status.is_some()
    }

    fn accept(
        &mut self,
        message: &Value,
        message_id: &str,
        trace: &mut ExecTrace,
    ) -> Result<(), ProviderError> {
        let text = |pointer: &str| message.pointer(pointer).and_then(Value::as_str);
        let channel = text("/channel").unwrap_or_default();
        let kind = text("/header/msg_type")
            .or_else(|| text("/msg_type"))
            .unwrap_or_default();
        trace.record_msg_type(kind);
        let state = text("/content/execution_state");
        // The server announces these without a parent, and the execution cannot finish.
        if channel == "iopub" && kind == "status" && matches!(state, Some("dead" | "restarting")) {
            return Err(ProviderError::Kernel {
                ename: "a kernel restart",
            });
        }
        if text("/parent_header/msg_id") != Some(message_id) {
            trace.unmatched_parent_msgs = trace.unmatched_parent_msgs.saturating_add(1);
            return Ok(());
        }
        match (channel, kind) {
            ("iopub", "stream") => {
                trace.saw_stream = true;
                let chunk = text("/content/text").unwrap_or_default();
                match text("/content/name") {
                    Some("stderr") => self.output.stderr.push_str(chunk),
                    _ => self.output.stdout.push_str(chunk),
                }
            }
            ("iopub", "execute_result") => {
                self.output.result = text("/content/data/text~1plain").map(str::to_string);
            }
            ("iopub", "execute_input") => {
                trace.saw_execute_input = true;
            }
            ("iopub", "error") => {
                self.error = Some(exception_name(text("/content/ename").unwrap_or_default()));
            }
            ("shell", "execute_reply") => {
                trace.saw_execute_reply = true;
                self.reply_status = Some(text("/content/status").unwrap_or("error").to_string());
            }
            ("iopub", "status") if state == Some("busy") => {
                trace.saw_busy = true;
            }
            ("iopub", "status") if state == Some("idle") => {
                trace.saw_execute_idle = true;
                self.idle = true;
            }
            _ => {}
        }
        Ok(())
    }

    fn into_output(self) -> Result<ExecutionOutput, ProviderError> {
        if let Some(ename) = self.error {
            return Err(ProviderError::Kernel { ename });
        }
        if self.reply_status.as_deref() != Some("ok") {
            return Err(ProviderError::Kernel {
                ename: "a failed execution",
            });
        }
        Ok(self.output)
    }
}

#[cfg(test)]
mod proxy_tests {
    use super::*;
    use axum::{Router, body::Bytes, extract::Request, routing::any};

    fn client(base: &str) -> JupyterClient {
        JupyterClient::new(
            Client::new(),
            &ConnectionInfo {
                url: base.into(),
                token: SecretProxyToken::new("test-secret"),
                expire_time: String::new(),
                expire_wall_s: 0,
                endpoint: None,
                runtime_version: None,
            },
            &EndpointConfig::default(),
        )
        .unwrap()
    }

    #[test]
    fn proxy_paths_reject_authority_and_traversal() {
        let client = client("http://127.0.0.1:1234/base");
        for path in [
            "api/x",
            "//evil/a",
            "/../secret",
            "/%2e%2e/x",
            "/%252e%252e/x",
            "/%2f/x",
            "/a@b",
            "/a%40b",
            "/a\r\nb",
            "/a%0db",
            "/https://evil",
        ] {
            assert!(client.proxy_url(path).is_err(), "accepted {path}");
        }
        assert_eq!(
            client.proxy_url("/api/kernels?x=1").unwrap().as_str(),
            "http://127.0.0.1:1234/base/api/kernels?x=1"
        );
    }

    #[tokio::test]
    async fn websocket_relay_replaces_token_and_transfers_frames() {
        async fn upstream(
            uri: axum::http::Uri,
            headers: axum::http::HeaderMap,
            ws: axum::extract::ws::WebSocketUpgrade,
        ) -> impl axum::response::IntoResponse {
            assert_eq!(
                uri.to_string(),
                "/base/api/kernels/k/channels?x=1&colab-runtime-proxy-token=test-secret"
            );
            assert!(!headers.contains_key("origin"));
            assert!(!headers.contains_key("authorization"));
            assert_eq!(headers["x-colab-runtime-proxy-token"], "test-secret");
            assert_eq!(headers["x-colab-client-agent"], CLIENT_AGENT);
            ws.on_upgrade(|mut socket| async move {
                if let Some(Ok(frame)) = socket.recv().await {
                    let _ = socket.send(frame).await;
                }
            })
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(any(upstream)))
                .await
                .unwrap();
        });
        let mut ws = client(&format!("http://{address}/base"))
            .connect_websocket("/api/kernels/k/channels?x=1&colab-runtime-proxy-token=wrong")
            .await
            .unwrap();
        ws.send(ProxyWsMessage::Text("hello".into())).await.unwrap();
        assert_eq!(
            ws.recv().await.unwrap(),
            Some(ProxyWsMessage::Text("hello".into()))
        );
        task.abort();
    }

    #[tokio::test]
    async fn http_relay_filters_headers_and_supplies_credential() {
        async fn upstream(request: Request) -> (axum::http::HeaderMap, Bytes) {
            assert_eq!(request.uri().to_string(), "/base/api/test?x=1");
            assert_eq!(
                request.headers()["x-colab-runtime-proxy-token"],
                "test-secret"
            );
            assert!(!request.headers().contains_key("authorization"));
            assert!(!request.headers().contains_key("x-nominated"));
            assert_eq!(request.headers()["x-safe"], "yes");
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(
                "x-colab-runtime-proxy-token",
                "should-not-leak".parse().unwrap(),
            );
            headers.insert("x-reply", "ok".parse().unwrap());
            (headers, Bytes::from_static(b"reply"))
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(any(upstream)))
                .await
                .unwrap();
        });
        let result = client(&format!("http://{address}/base"))
            .forward_http(
                Method::POST,
                "/api/test?x=1",
                &[
                    ("authorization".into(), "stolen".into()),
                    ("x-colab-runtime-proxy-token".into(), "wrong".into()),
                    ("connection".into(), "x-nominated".into()),
                    ("x-nominated".into(), "remove".into()),
                    ("x-safe".into(), "yes".into()),
                ],
                b"test".to_vec(),
            )
            .await
            .unwrap();
        assert_eq!(result.status, 200);
        assert_eq!(result.body, b"reply");
        assert!(result.headers.contains(&("x-reply".into(), "ok".into())));
        assert!(
            !result
                .headers
                .iter()
                .any(|(name, _)| name.contains("token"))
        );
        task.abort();
    }

    fn encode_default_ws_binary(buffers: &[&[u8]]) -> Vec<u8> {
        let nbufs = buffers.len() as u32;
        let header_len = 4 * (buffers.len() + 1);
        let mut out = Vec::new();
        out.extend_from_slice(&nbufs.to_be_bytes());
        let mut offset = header_len;
        for buf in buffers {
            out.extend_from_slice(&(offset as u32).to_be_bytes());
            offset += buf.len();
        }
        for buf in buffers {
            out.extend_from_slice(buf);
        }
        out
    }

    #[test]
    fn decode_default_ws_binary_frame() {
        let json_msg = br#"{"header":{"msg_type":"stream"},"channel":"iopub"}"#;
        let multi = encode_default_ws_binary(&[json_msg, b"\x01\x02\x03"]);
        assert_eq!(decode_default_ws_binary(&multi).unwrap()["channel"], "iopub");

        let single = encode_default_ws_binary(&[json_msg]);
        assert_eq!(
            decode_default_ws_binary(&single).unwrap()["header"]["msg_type"],
            "stream"
        );

        assert!(decode_default_ws_binary(b"short").is_err());
        // nbufs = 0 is invalid.
        assert!(decode_default_ws_binary(&[0, 0, 0, 0, 0, 0, 0, 8]).is_err());
        // json_start < header_end is invalid.
        assert!(decode_default_ws_binary(&[0, 0, 0, 1, 0, 0, 0, 4, b'{', b'}']).is_err());
        // json_end > len is invalid.
        assert!(
            decode_default_ws_binary(&[0, 0, 0, 2, 0, 0, 0, 12, 0, 0, 0, 99, b'{', b'}']).is_err()
        );
        // Non-monotonic multi-buffer offsets are invalid.
        assert!(
            decode_default_ws_binary(&[
                0, 0, 0, 3, 0, 0, 0, 16, 0, 0, 0, 18, 0, 0, 0, 17, b'{', b'}', b'a', b'b'
            ])
            .is_err()
        );
        // Trailing buffer offset beyond payload length is invalid.
        assert!(
            decode_default_ws_binary(&[
                0, 0, 0, 3, 0, 0, 0, 16, 0, 0, 0, 18, 0, 0, 0, 99, b'{', b'}', b'a', b'b'
            ])
            .is_err()
        );
    }

    #[tokio::test]
    async fn execute_retries_kernel_info_until_iopub_ready_and_handles_binary_and_ping() {
        let saw_pong = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_pong_server = saw_pong.clone();
        async fn upstream(
            axum::extract::State(saw_pong): axum::extract::State<
                std::sync::Arc<std::sync::atomic::AtomicBool>,
            >,
            uri: axum::http::Uri,
            headers: axum::http::HeaderMap,
            ws: axum::extract::ws::WebSocketUpgrade,
        ) -> impl axum::response::IntoResponse {
            let parsed = Url::parse(&format!("https://example.invalid{uri}")).unwrap();
            let pairs: std::collections::BTreeMap<String, String> =
                parsed.query_pairs().into_owned().collect();
            let query_session = pairs.get("session_id").cloned().unwrap_or_default();
            assert!(!query_session.is_empty());
            assert_eq!(
                pairs.get("token").map(String::as_str),
                Some("test-secret")
            );
            assert!(!pairs.contains_key("colab-runtime-proxy-token"));
            assert_eq!(headers["x-colab-runtime-proxy-token"], "test-secret");
            assert_eq!(headers["x-colab-client-agent"], CLIENT_AGENT);
            assert!(!headers.contains_key("origin"));
            assert!(!headers.contains_key("authorization"));

            ws.on_upgrade(move |mut socket| async move {
                use axum::extract::ws::Message as AxumMsg;

                let mut ki_count = 0usize;
                while let Some(Ok(frame)) = socket.recv().await {
                    if let AxumMsg::Pong(payload) = &frame {
                        if payload.as_ref() == b"hi" {
                            saw_pong.store(true, std::sync::atomic::Ordering::SeqCst);
                        }
                        continue;
                    }
                    let AxumMsg::Text(text) = frame else {
                        continue;
                    };
                    let req: Value = serde_json::from_str(&text).unwrap();
                    let msg_type = req["header"]["msg_type"].as_str().unwrap();
                    let msg_id = req["header"]["msg_id"].as_str().unwrap();
                    assert_eq!(req["header"]["session"].as_str(), Some(query_session.as_str()));
                    assert_eq!(req["msg_id"].as_str(), Some(msg_id));
                    assert_eq!(req["msg_type"].as_str(), Some(msg_type));
                    assert!(req.get("buffers").is_none());

                    if msg_type == "kernel_info_request" {
                        ki_count += 1;
                        if ki_count == 1 {
                            // Simulate slow ZMQ PUB/SUB joiner: shell replies, matching IOPub idle
                            // never arrives, and an unrelated idle must not satisfy readiness.
                            let reply = json!({
                                "header": {"msg_type": "kernel_info_reply"},
                                "parent_header": {"msg_id": msg_id},
                                "metadata": {},
                                "content": {"status": "ok", "protocol_version": "5.3"},
                                "channel": "shell",
                            });
                            let unrelated_idle = json!({
                                "header": {"msg_type": "status"},
                                "parent_header": {},
                                "metadata": {},
                                "content": {"execution_state": "idle"},
                                "channel": "iopub",
                            });
                            let _ = socket.send(AxumMsg::Text(reply.to_string().into())).await;
                            let _ = socket
                                .send(AxumMsg::Text(unrelated_idle.to_string().into()))
                                .await;
                        } else {
                            let busy = json!({
                                "header": {"msg_type": "status"},
                                "parent_header": {"msg_id": msg_id},
                                "metadata": {},
                                "content": {"execution_state": "busy"},
                                "channel": "iopub",
                            });
                            let reply = json!({
                                "header": {"msg_type": "kernel_info_reply"},
                                "parent_header": {"msg_id": msg_id},
                                "metadata": {},
                                "content": {"status": "ok", "protocol_version": "5.3"},
                                "channel": "shell",
                            });
                            let idle = json!({
                                "header": {"msg_type": "status"},
                                "parent_header": {"msg_id": msg_id},
                                "metadata": {},
                                "content": {"execution_state": "idle"},
                                "channel": "iopub",
                            });
                            let _ = socket.send(AxumMsg::Text(busy.to_string().into())).await;
                            let _ = socket.send(AxumMsg::Text(reply.to_string().into())).await;
                            let _ = socket.send(AxumMsg::Text(idle.to_string().into())).await;
                        }
                    } else if msg_type == "execute_request" {
                        assert_eq!(ki_count, 2);
                        let _ = socket.send(AxumMsg::Ping(b"hi".to_vec().into())).await;
                        while let Some(Ok(reply_frame)) = socket.recv().await {
                            if let AxumMsg::Pong(payload) = reply_frame
                                && payload.as_ref() == b"hi"
                            {
                                saw_pong.store(true, std::sync::atomic::Ordering::SeqCst);
                                break;
                            }
                        }
                        let stream_json = json!({
                            "header": {"msg_type": "stream"},
                            "parent_header": {"msg_id": msg_id},
                            "metadata": {},
                            "content": {"name": "stdout", "text": "hello-binary\n"},
                            "channel": "iopub",
                        })
                        .to_string();
                        let bin = encode_default_ws_binary(&[stream_json.as_bytes()]);
                        let _ = socket.send(AxumMsg::Binary(bin.into())).await;
                        let reply = json!({
                            "header": {"msg_type": "execute_reply"},
                            "parent_header": {"msg_id": msg_id},
                            "metadata": {},
                            "content": {"status": "ok"},
                            "channel": "shell",
                        });
                        let idle = json!({
                            "header": {"msg_type": "status"},
                            "parent_header": {"msg_id": msg_id},
                            "metadata": {},
                            "content": {"execution_state": "idle"},
                            "channel": "iopub",
                        });
                        let _ = socket.send(AxumMsg::Text(reply.to_string().into())).await;
                        let _ = socket.send(AxumMsg::Text(idle.to_string().into())).await;
                        break;
                    }
                }
            })
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().fallback(any(upstream)).with_state(saw_pong_server),
            )
            .await
            .unwrap();
        });
        let output = client(&format!("http://{address}/base"))
            .execute("kernel-1", "print('ok')", Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(output.stdout, "hello-binary\n");
        assert!(saw_pong.load(std::sync::atomic::Ordering::SeqCst), "server did not receive Pong");
        task.abort();
    }

    #[tokio::test]
    async fn check_ready_validates_json_array_and_proxy_auth() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let step = Arc::new(AtomicUsize::new(0));
        let server_step = Arc::clone(&step);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let app = Router::new()
                .fallback(any(move |request: Request| {
                    let s = Arc::clone(&server_step);
                    async move {
                        assert_eq!(request.method(), Method::GET);
                        assert_eq!(request.uri().path(), "/base/api/kernels");
                        assert_eq!(
                            request.headers()["x-colab-runtime-proxy-token"],
                            "test-secret"
                        );
                        assert_eq!(request.headers()["x-colab-client-agent"], CLIENT_AGENT);
                        match s.fetch_add(1, Ordering::SeqCst) {
                            0 => (StatusCode::OK, "[]"),
                            1 => (StatusCode::OK, "{}"),
                            _ => (StatusCode::SERVICE_UNAVAILABLE, "not ready"),
                        }
                    }
                }));
            axum::serve(listener, app).await.unwrap();
        });
        let jupyter = client(&format!("http://{address}/base"));
        assert_eq!(jupyter.check_ready().await, Ok(()));
        assert_eq!(
            jupyter.check_ready().await,
            Err(ProviderError::Malformed("kernel list"))
        );
        assert_eq!(
            jupyter.check_ready().await,
            Err(ProviderError::Status {
                status: 503,
                rpc_status: None
            })
        );
        task.abort();
    }

    #[tokio::test]
    async fn create_kernel_respects_extended_timeout_over_check_ready() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let app = Router::new().fallback(any(|request: Request| async move {
                assert_eq!(request.uri().path(), "/base/api/kernels");
                tokio::time::sleep(Duration::from_millis(250)).await;
                if request.method() == Method::POST {
                    (StatusCode::CREATED, r#"{"id":"kernel-1"}"#)
                } else {
                    (StatusCode::OK, "[]")
                }
            }));
            axum::serve(listener, app).await.unwrap();
        });
        let http = crate::http::build_client_with_timeout(
            &EndpointConfig::default(),
            Duration::from_millis(600),
        )
        .unwrap();
        let jupyter = JupyterClient {
            http,
            base: Url::parse(&format!("http://{address}/base")).unwrap(),
            token: SecretProxyToken::new("test-secret"),
            request_timeout: Duration::from_millis(150),
            create_kernel_timeout: Duration::from_millis(600),
            step_timeout: Duration::from_secs(3),
        };
        assert_eq!(jupyter.check_ready().await, Err(ProviderError::Timeout));
        assert_eq!(jupyter.create_kernel().await, Ok("kernel-1".into()));
        task.abort();
    }

    #[tokio::test]
    async fn websocket_connect_uses_request_timeout_over_step_timeout() {
        async fn delayed_upgrade(ws: axum::extract::ws::WebSocketUpgrade) -> impl axum::response::IntoResponse {
            tokio::time::sleep(Duration::from_millis(200)).await;
            ws.on_upgrade(|mut socket| async move {
                let _ = socket.send(axum::extract::ws::Message::Text("pong".into())).await;
            })
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, Router::new().fallback(any(delayed_upgrade)))
                .await
                .unwrap();
        });
        let jupyter = JupyterClient {
            http: Client::new(),
            base: Url::parse(&format!("http://{address}/base")).unwrap(),
            token: SecretProxyToken::new("test-secret"),
            request_timeout: Duration::from_millis(600),
            create_kernel_timeout: Duration::from_millis(600),
            step_timeout: Duration::from_millis(50),
        };
        let mut ws = jupyter
            .connect_websocket("/api/kernels/k/channels")
            .await
            .unwrap();
        assert_eq!(
            ws.recv().await.unwrap(),
            Some(ProxyWsMessage::Text("pong".into()))
        );

        let too_short = JupyterClient {
            request_timeout: Duration::from_millis(50),
            step_timeout: Duration::from_secs(5),
            ..jupyter
        };
        assert_eq!(
            too_short
                .connect_websocket("/api/kernels/k/channels")
                .await
                .err()
                .expect("expected websocket connect timeout"),
            ProviderError::Timeout
        );
        task.abort();
    }
}
