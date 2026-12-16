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
use crate::http::{CLIENT_AGENT, MAX_BODY_BYTES, bounded_text, send};
use crate::rfc3339;
use crate::secret::SecretProxyToken;
use crate::types::ConnectionInfo;

const TOKEN_HEADER: HeaderName = HeaderName::from_static("x-colab-runtime-proxy-token");
const AGENT_HEADER: HeaderName = HeaderName::from_static("x-colab-client-agent");
const TOKEN_QUERY: &str = "colab-runtime-proxy-token";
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
    error: Option<String>,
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
                ename: "a kernel restart".into(),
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
                self.error = Some(bounded_text(text("/content/ename").unwrap_or("Error")));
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
                ename: "a failed execution".into(),
            });
        }
        Ok(self.output)
    }
}
