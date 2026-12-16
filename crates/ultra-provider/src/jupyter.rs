//! Jupyter kernel calls over HTTP and the default JSON WebSocket protocol.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::{Client, Method, RequestBuilder, StatusCode, Url};
use serde_json::{Value, json};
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
pub struct ProxyWebSocket {
    socket: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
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
    /// Limit for the WebSocket connect and for its close.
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
            .insert(AGENT_HEADER, HeaderValue::from_static(CLIENT_AGENT));
        let limits = WebSocketConfig::default()
            .max_message_size(Some(MAX_BODY_BYTES))
            .max_frame_size(Some(MAX_BODY_BYTES));
        let connect = connect_async_with_config(request, Some(limits), true)
            .with_subscriber(NoSubscriber::default());
        let (socket, _) = tokio::time::timeout(self.step_timeout, connect)
            .await
            .map_err(|_| ProviderError::Timeout)?
            .map_err(|e| ws_error(&e))?;
        Ok(ProxyWebSocket { socket })
    }

    /// Start a Python kernel and return its ID.
    pub async fn create_kernel(&self) -> Result<String, ProviderError> {
        let request = self
            .request(Method::POST, "/api/kernels")?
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
        let reply = send(self.request(Method::DELETE, &path)?).await?;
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
        tokio::time::timeout(timeout, self.execute_without_limit(id, code))
            .await
            .map_err(|_| ProviderError::Timeout)?
    }

    async fn execute_without_limit(
        &self,
        id: &str,
        code: &str,
    ) -> Result<ExecutionOutput, ProviderError> {
        let mut url = self.url(&format!("/api/kernels/{id}/channels"));
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme)
            .map_err(|()| ProviderError::WebSocket)?;
        url.query_pairs_mut()
            .append_pair(TOKEN_QUERY, self.token.expose());

        // The request has no `Origin` header. The runtime refuses a cross-origin upgrade.
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|_| ProviderError::WebSocket)?;
        request.headers_mut().insert(
            "x-colab-client-agent",
            HeaderValue::from_static(CLIENT_AGENT),
        );
        let limits = WebSocketConfig::default()
            .max_message_size(Some(MAX_BODY_BYTES))
            .max_frame_size(Some(MAX_BODY_BYTES));
        // `tungstenite` logs the whole upgrade request, which holds the token, at trace level.
        let connect = connect_async_with_config(request, Some(limits), true)
            .with_subscriber(NoSubscriber::default());
        let (mut socket, _) = tokio::time::timeout(self.step_timeout, connect)
            .await
            .map_err(|_| ProviderError::Timeout)?
            .map_err(|e| ws_error(&e))?;

        let message_id = Uuid::new_v4().simple().to_string();
        let execute = execute_request(&message_id, code);
        socket
            .send(Message::text(execute.to_string()))
            .await
            .map_err(|e| ws_error(&e))?;

        let mut collector = Collector::default();
        let mut received = 0;
        while !collector.finished() {
            let frame = socket
                .next()
                .await
                .ok_or(ProviderError::WebSocket)?
                .map_err(|e| ws_error(&e))?;
            let text = match frame {
                Message::Text(text) => text,
                Message::Close(_) => return Err(ProviderError::WebSocket),
                _ => continue,
            };
            received += text.len();
            if received > MAX_EXECUTION_BYTES {
                return Err(ProviderError::BodyTooLarge);
            }
            let message: Value = serde_json::from_str(&text)
                .map_err(|_| ProviderError::Malformed("kernel message"))?;
            collector.accept(&message, &message_id)?;
        }
        // The result is complete. A failed close changes nothing.
        let _ = tokio::time::timeout(self.step_timeout, socket.close(None)).await;
        collector.into_output()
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

fn execute_request(message_id: &str, code: &str) -> Value {
    json!({
        "header": {
            "msg_id": message_id,
            "msg_type": "execute_request",
            "username": CLIENT_AGENT,
            "session": Uuid::new_v4().simple().to_string(),
            "date": rfc3339::format(now_wall_s()),
            "version": "5.3",
        },
        "parent_header": {},
        "metadata": {},
        "content": {
            "code": code,
            "silent": false,
            "store_history": false,
            "user_expressions": {},
            "allow_stdin": false,
            "stop_on_error": true,
        },
        "buffers": [],
        "channel": "shell",
    })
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

    fn accept(&mut self, message: &Value, message_id: &str) -> Result<(), ProviderError> {
        let text = |pointer: &str| message.pointer(pointer).and_then(Value::as_str);
        let kind = text("/header/msg_type").unwrap_or_default();
        let state = text("/content/execution_state");
        // The server announces these without a parent, and the execution cannot finish.
        if kind == "status" && matches!(state, Some("dead" | "restarting")) {
            return Err(ProviderError::Kernel {
                ename: "a kernel restart",
            });
        }
        if text("/parent_header/msg_id") != Some(message_id) {
            return Ok(());
        }
        match kind {
            "stream" => {
                let chunk = text("/content/text").unwrap_or_default();
                match text("/content/name") {
                    Some("stderr") => self.output.stderr.push_str(chunk),
                    _ => self.output.stdout.push_str(chunk),
                }
            }
            "execute_result" => {
                self.output.result = text("/content/data/text~1plain").map(str::to_string);
            }
            "error" => {
                self.error = Some(exception_name(
                    text("/content/ename").unwrap_or_default(),
                ));
            }
            "execute_reply" => {
                self.reply_status = Some(text("/content/status").unwrap_or("error").to_string());
            }
            "status" if state == Some("idle") => self.idle = true,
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
}
