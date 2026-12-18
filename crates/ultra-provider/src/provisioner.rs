//! The capability that starts runtimes and follows their operations.

use std::future::Future;
use std::time::Duration;

use reqwest::{Client, Method, StatusCode};
use serde_json::json;

use crate::auth::VerifiedSession;
use crate::config::EndpointConfig;
use crate::error::ProviderError;
use crate::http::{build_client, public_request, send};
use crate::resource::{operation_name, runtime_id};
use crate::runtimes;
use crate::types::{CreateOutcome, CreateRequest, OperationState, RuntimeResource};
use crate::wire;

/// Default pinned Colab runtime image version requested on create.
///
/// Google Colab's `v1beta` API omits `Runtime.version` when `"version": ""` (the rolling
/// latest image) is requested. Pinning an explicit version from the Colab Runtime Version FAQ
/// ensures the provider reports a concrete `Runtime.version` for Gate G4 and attach-time
/// image verification.
pub const DEFAULT_PINNED_RUNTIME_VERSION: &str = "2026.10";

fn is_valid_runtime_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 64
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// Starts runtimes. It cannot delete one and cannot read a proxy token.
pub trait Provisioner: Send + Sync {
    /// Send one create request. The method never sends it twice.
    ///
    /// `Err` means that nothing left this machine. After dispatch, every result is `Ok`.
    fn create_runtime(
        &self,
        session: &VerifiedSession,
        request: &CreateRequest,
    ) -> impl Future<Output = Result<CreateOutcome, ProviderError>> + Send;

    /// `None` means that the provider knows no runtime with this name.
    fn get_runtime(
        &self,
        session: &VerifiedSession,
        name: &str,
    ) -> impl Future<Output = Result<Option<RuntimeResource>, ProviderError>> + Send;

    /// `GET` the operation. If the server does not serve `GET`, use `:wait`.
    fn poll_operation(
        &self,
        session: &VerifiedSession,
        name: &str,
    ) -> impl Future<Output = Result<OperationState, ProviderError>> + Send;

    /// Let the server hold the request until the operation ends or `timeout` passes.
    fn wait_operation(
        &self,
        session: &VerifiedSession,
        name: &str,
        timeout: Duration,
    ) -> impl Future<Output = Result<OperationState, ProviderError>> + Send;
}

#[derive(Debug, Clone)]
pub struct ColabProvisioner {
    config: EndpointConfig,
    http: Client,
}

impl ColabProvisioner {
    pub fn new(config: EndpointConfig) -> Result<Self, ProviderError> {
        Ok(Self {
            http: build_client(&config)?,
            config,
        })
    }
}

impl Provisioner for ColabProvisioner {
    async fn create_runtime(
        &self,
        session: &VerifiedSession,
        request: &CreateRequest,
    ) -> Result<CreateOutcome, ProviderError> {
        runtime_id(&request.runtime_id)?;
        if request.request_id.get_version_num() != 4 {
            return Err(ProviderError::InvalidArgument("request ID is not a UUIDv4"));
        }
        let spec = &request.spec;
        if [&spec.variant, &spec.accelerator, &spec.shape]
            .iter()
            .any(|part| part.is_empty())
        {
            return Err(ProviderError::InvalidArgument("runtime specification"));
        }
        if !is_valid_runtime_version(&request.version) {
            return Err(ProviderError::InvalidArgument("runtime version"));
        }
        let call = public_request(
            &self.http,
            &self.config,
            session,
            Method::POST,
            "/v1beta/runtimes",
        )?
        .query(&[
            ("requestId", request.request_id.to_string().as_str()),
            ("runtimeId", request.runtime_id.as_str()),
        ])
        .json(&json!({
            "runtimeSpec": {
                "variant": spec.variant,
                "accelerator": spec.accelerator,
                "shape": spec.shape,
            },
            "version": request.version,
        }));
        Ok(match send(call).await {
            Err(error) => CreateOutcome::Ambiguous {
                reason: error.to_string(),
                http_status: None,
                rpc_status: None,
            },
            Ok(reply) => {
                wire::create_outcome(reply.status, reply.body.as_deref(), &request.runtime_id)
            }
        })
    }

    async fn get_runtime(
        &self,
        session: &VerifiedSession,
        name: &str,
    ) -> Result<Option<RuntimeResource>, ProviderError> {
        runtimes::get_runtime(&self.http, &self.config, session, name).await
    }

    async fn poll_operation(
        &self,
        session: &VerifiedSession,
        name: &str,
    ) -> Result<OperationState, ProviderError> {
        let path = format!("/v1/{}", operation_name(name)?);
        let request = public_request(&self.http, &self.config, session, Method::GET, &path)?;
        let reply = send(request).await?;
        if matches!(
            reply.status,
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED
        ) {
            let error = reply.error();
            return self
                .wait_operation(session, name, Duration::ZERO)
                .await
                .map_err(|_| error);
        }
        wire::operation(&reply.success_body()?, name)
    }

    async fn wait_operation(
        &self,
        session: &VerifiedSession,
        name: &str,
        timeout: Duration,
    ) -> Result<OperationState, ProviderError> {
        let path = format!("/v1/{}:wait", operation_name(name)?);
        // The server must answer before this client gives up.
        let held = timeout.min(self.config.request_timeout() * 3 / 4);
        let request = public_request(&self.http, &self.config, session, Method::POST, &path)?.json(
            &json!({ "timeout": format!("{}.{:03}s", held.as_secs(), held.subsec_millis()) }),
        );
        wire::operation(&send(request).await?.success_body()?, name)
    }
}
