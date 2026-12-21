//! The read-only capability: identity, usage, subscription, catalogue and inventory.

use std::future::Future;

use reqwest::{Client, header};

use crate::auth::{VerifiedSession, fetch_identity, fetch_subject_id};
use crate::config::{EndpointConfig, join};
use crate::error::ProviderError;
use crate::http::{CLIENT_AGENT, build_client, public_request, send};
use crate::runtimes::{collect_pages, list_runtimes};
use crate::types::{AccountCheck, RuntimeResource, RuntimeSpecOption, Subscription, UsageReading};
use crate::wire;

/// Reads account state. It has no method that changes anything.
pub trait Observer: Send + Sync {
    fn verified_subject_id(
        &self,
        session: &VerifiedSession,
    ) -> impl Future<Output = Result<String, ProviderError>> + Send;

    fn usage(
        &self,
        session: &VerifiedSession,
    ) -> impl Future<Output = Result<UsageReading, ProviderError>> + Send;

    fn subscription(
        &self,
        session: &VerifiedSession,
    ) -> impl Future<Output = Result<Subscription, ProviderError>> + Send;

    fn runtime_specs(
        &self,
        session: &VerifiedSession,
    ) -> impl Future<Output = Result<Vec<RuntimeSpecOption>, ProviderError>> + Send;

    /// Every runtime of the account, or `None` if any part of the list is not known.
    fn runtime_inventory(
        &self,
        session: &VerifiedSession,
    ) -> impl Future<Output = Option<Vec<RuntimeResource>>> + Send;
}

#[derive(Debug, Clone)]
pub struct ColabObserver {
    config: EndpointConfig,
    http: Client,
}

impl ColabObserver {
    pub fn new(config: EndpointConfig) -> Result<Self, ProviderError> {
        Ok(Self {
            http: build_client(&config)?,
            config,
        })
    }

    /// Confirm the account first, then make the four reads together.
    pub async fn check_account(
        &self,
        session: &VerifiedSession,
    ) -> Result<AccountCheck, ProviderError> {
        let identity = fetch_identity(&self.http, &self.config, session.access_token()).await?;
        if identity.verified_subject_id != session.verified_subject_id() {
            return Err(ProviderError::SubjectMismatch);
        }
        let verified_email_hash = identity
            .verified_email_hash
            .or_else(|| session.verified_email_hash().map(str::to_string));
        let (usage, subscription, runtime_specs, runtime_inventory) = tokio::join!(
            self.usage(session),
            self.subscription(session),
            self.runtime_specs(session),
            list_runtimes(&self.http, &self.config, session),
        );
        if let Err(error) = &runtime_inventory
            && *error != ProviderError::QuotaProjectMissing
        {
            tracing::warn!(%error, "runtime inventory is incomplete");
        }
        Ok(AccountCheck {
            verified_subject_id: identity.verified_subject_id,
            verified_email_hash,
            usage,
            subscription,
            runtime_specs,
            runtime_inventory,
        })
    }
}

impl Observer for ColabObserver {
    async fn verified_subject_id(
        &self,
        session: &VerifiedSession,
    ) -> Result<String, ProviderError> {
        fetch_subject_id(&self.http, &self.config, session.access_token()).await
    }

    async fn usage(&self, session: &VerifiedSession) -> Result<UsageReading, ProviderError> {
        let request = self
            .http
            .get(join(&self.config.colab, "/tun/m/ccu-info"))
            .query(&[("authuser", "0")])
            .bearer_auth(session.access_token().expose())
            .header(header::ACCEPT, "application/json")
            .header("X-Colab-Client-Agent", CLIENT_AGENT);
        wire::usage(&send(request).await?.success_body()?)
    }

    async fn subscription(&self, session: &VerifiedSession) -> Result<Subscription, ProviderError> {
        let request = public_request(
            &self.http,
            &self.config,
            session,
            reqwest::Method::GET,
            "/v1beta/subscription",
        )?;
        wire::subscription(&send(request).await?.success_body()?)
    }

    async fn runtime_specs(
        &self,
        session: &VerifiedSession,
    ) -> Result<Vec<RuntimeSpecOption>, ProviderError> {
        collect_pages(
            &self.http,
            &self.config,
            session,
            "/v1beta/runtimespecs",
            None,
            wire::runtime_specs_page,
        )
        .await
    }

    async fn runtime_inventory(&self, session: &VerifiedSession) -> Option<Vec<RuntimeResource>> {
        list_runtimes(&self.http, &self.config, session)
            .await
            .inspect_err(|error| tracing::debug!(%error, "runtime inventory is incomplete"))
            .ok()
    }
}
