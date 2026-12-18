//! One bounded HTTP client builder, one bounded response reader and the Google request headers.

use std::time::Duration;

use reqwest::{Client, Method, RequestBuilder, StatusCode, header, redirect, retry};
use serde_json::Value;

use crate::auth::VerifiedSession;
use crate::config::{EndpointConfig, join};
use crate::error::ProviderError;
use crate::resource::project_id;

/// The canonical RPC status names. No other text of a reply reaches an error or a log.
const RPC_STATUSES: [&str; 17] = [
    "OK",
    "CANCELLED",
    "UNKNOWN",
    "INVALID_ARGUMENT",
    "DEADLINE_EXCEEDED",
    "NOT_FOUND",
    "ALREADY_EXISTS",
    "PERMISSION_DENIED",
    "RESOURCE_EXHAUSTED",
    "FAILED_PRECONDITION",
    "ABORTED",
    "OUT_OF_RANGE",
    "UNIMPLEMENTED",
    "INTERNAL",
    "UNAVAILABLE",
    "DATA_LOSS",
    "UNAUTHENTICATED",
];

/// Largest response body that the crate reads, after decompression.
pub(crate) const MAX_BODY_BYTES: usize = 1 << 20;
/// Value of `X-Colab-Client-Agent`.
pub(crate) const CLIENT_AGENT: &str = "ultra-cockpit";

/// No proxy, no redirect, no automatic retry and bounded times.
pub(crate) fn build_client(config: &EndpointConfig) -> Result<Client, ProviderError> {
    build_client_with_timeout(config, config.request_timeout())
}

pub(crate) fn build_client_with_timeout(
    config: &EndpointConfig,
    timeout: Duration,
) -> Result<Client, ProviderError> {
    config.validate()?;
    Client::builder()
        .use_rustls_tls()
        .no_proxy()
        .redirect(redirect::Policy::none())
        .retry(retry::never())
        .connect_timeout(config.connect_timeout())
        .timeout(timeout)
        .tcp_nodelay(true)
        .build()
        .map_err(|_| ProviderError::ClientBuild)
}

/// A reply with a status. The body can fail on its own after the status arrived.
pub(crate) struct Reply {
    pub status: StatusCode,
    pub body: Result<Vec<u8>, ProviderError>,
}

impl Reply {
    pub fn success_body(self) -> Result<Vec<u8>, ProviderError> {
        if !self.status.is_success() {
            return Err(self.error());
        }
        self.body
    }

    /// The error for a reply that is not a success.
    pub fn error(&self) -> ProviderError {
        if self.status == StatusCode::UNAUTHORIZED {
            return ProviderError::Unauthorized;
        }
        ProviderError::Status {
            status: self.status.as_u16(),
            rpc_status: self.body.as_deref().ok().and_then(rpc_status),
        }
    }
}

/// The `reqwest` error holds the URL, so only its class leaves this function.
fn transport_error(error: &reqwest::Error) -> ProviderError {
    if error.is_timeout() {
        ProviderError::Timeout
    } else if error.is_connect() {
        ProviderError::Connect
    } else {
        ProviderError::Transport
    }
}

pub(crate) async fn send(request: RequestBuilder) -> Result<Reply, ProviderError> {
    let mut response = request.send().await.map_err(|e| transport_error(&e))?;
    let status = response.status();
    let body = read_body(&mut response).await;
    Ok(Reply { status, body })
}

async fn read_body(response: &mut reqwest::Response) -> Result<Vec<u8>, ProviderError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| transport_error(&e))? {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            return Err(ProviderError::BodyTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// `error.status` of a Google RPC error, if it is a canonical name. The message of the reply is
/// never read: it can hold any text.
pub(crate) fn rpc_status(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let status = value.pointer("/error/status").and_then(Value::as_str)?;
    RPC_STATUSES.contains(&status).then(|| status.to_string())
}

/// A request to the Colaboratory public API. Only this surface gets the quota project.
pub(crate) fn public_request(
    client: &Client,
    config: &EndpointConfig,
    session: &VerifiedSession,
    method: Method,
    path: &str,
) -> Result<RequestBuilder, ProviderError> {
    let project = session
        .quota_project()
        .filter(|p| project_id(p))
        .ok_or(ProviderError::QuotaProjectMissing)?;
    Ok(client
        .request(method, join(&config.public_api, path))
        .bearer_auth(session.access_token().expose())
        .header("X-Goog-User-Project", project)
        .header(header::ACCEPT, "application/json"))
}
