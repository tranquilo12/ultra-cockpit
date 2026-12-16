//! The stop capability. It has its own connection pool, so slow reads elsewhere cannot delay it.

use std::future::Future;

use reqwest::{Client, Method, StatusCode};
use serde_json::Value;

use crate::auth::VerifiedSession;
use crate::config::EndpointConfig;
use crate::error::ProviderError;
use crate::http::{build_client, public_request, send};
use crate::resource::{operation_name, runtime_name};
use crate::runtimes::{get_runtime, list_runtimes};
use crate::types::{Absence, DeleteOutcome};

/// Stops runtimes and proves that they are gone.
pub trait Terminator: Send + Sync {
    /// Send one `DELETE`. The method never retries, and it never sends `allowMissing`.
    fn delete_runtime(
        &self,
        session: &VerifiedSession,
        name: &str,
    ) -> impl Future<Output = Result<DeleteOutcome, ProviderError>> + Send;

    /// `Absent` needs a 404 and a complete inventory that omits the name.
    fn verify_absent(
        &self,
        session: &VerifiedSession,
        name: &str,
    ) -> impl Future<Output = Absence> + Send;
}

#[derive(Debug, Clone)]
pub struct ColabTerminator {
    config: EndpointConfig,
    http: Client,
}

impl ColabTerminator {
    pub fn new(config: EndpointConfig) -> Result<Self, ProviderError> {
        Ok(Self {
            http: build_client(&config)?,
            config,
        })
    }
}

impl Terminator for ColabTerminator {
    async fn delete_runtime(
        &self,
        session: &VerifiedSession,
        name: &str,
    ) -> Result<DeleteOutcome, ProviderError> {
        let path = format!("/v1beta/{}", runtime_name(name)?);
        let request = public_request(&self.http, &self.config, session, Method::DELETE, &path)?;
        let reply = send(request).await?;
        if reply.status == StatusCode::NOT_FOUND {
            return Ok(DeleteOutcome::NotFoundAcceptanceUnobserved);
        }
        // The status is the acceptance. The body only adds the operation name, and a caller
        // proves the stop with `verify_absent`. A reply that is cut off is a transport error.
        let body = reply.success_body()?;
        let operation_name = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|value| value.get("name")?.as_str().map(str::to_string))
            .filter(|name| operation_name(name).is_ok());
        Ok(DeleteOutcome::Accepted { operation_name })
    }

    async fn verify_absent(&self, session: &VerifiedSession, name: &str) -> Absence {
        match get_runtime(&self.http, &self.config, session, name).await {
            Ok(Some(_)) => return Absence::Present,
            Ok(None) => {}
            Err(error) => {
                tracing::debug!(%error, "absence check: the runtime read failed");
                return Absence::Incomplete;
            }
        }
        match list_runtimes(&self.http, &self.config, session).await {
            Ok(runtimes) if runtimes.iter().any(|r| r.name == name) => Absence::Present,
            Ok(_) => Absence::Absent,
            Err(error) => {
                tracing::debug!(%error, "absence check: the inventory is incomplete");
                Absence::Incomplete
            }
        }
    }
}
