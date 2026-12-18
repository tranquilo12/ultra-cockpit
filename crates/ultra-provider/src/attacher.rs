//! The only capability that reads a proxy token and reaches a runtime's Jupyter server.

use std::future::Future;

use reqwest::{Client, Method};

use crate::auth::VerifiedSession;
use crate::config::{EndpointConfig, secure_url};
use crate::error::ProviderError;
use crate::http::{build_client, build_client_with_timeout, public_request, send};
use crate::jupyter::JupyterClient;
use crate::resource::runtime_name;
use crate::types::ConnectionInfo;
use crate::wire;

/// Connects to a runtime. It cannot start or delete one.
pub trait Attacher: Send + Sync {
    fn fetch_connection_info(
        &self,
        session: &VerifiedSession,
        name: &str,
    ) -> impl Future<Output = Result<ConnectionInfo, ProviderError>> + Send;

    /// A Jupyter client for one connection. It never carries the Google access token.
    fn jupyter(&self, connection: &ConnectionInfo) -> Result<JupyterClient, ProviderError>;
}

#[derive(Debug, Clone)]
pub struct ColabAttacher {
    config: EndpointConfig,
    api: Client,
    proxy: Client,
}

impl ColabAttacher {
    pub fn new(config: EndpointConfig) -> Result<Self, ProviderError> {
        Ok(Self {
            api: build_client(&config)?,
            proxy: build_client_with_timeout(&config, config.proxy_request_timeout())?,
            config,
        })
    }
}

impl Attacher for ColabAttacher {
    async fn fetch_connection_info(
        &self,
        session: &VerifiedSession,
        name: &str,
    ) -> Result<ConnectionInfo, ProviderError> {
        let path = format!("/v1beta/{}", runtime_name(name)?);
        let request = public_request(&self.api, &self.config, session, Method::GET, &path)?;
        let info = wire::connection_info(&send(request).await?.success_body()?, name)?;
        let proxy = secure_url(&info.url)?;
        // Plain HTTP to a loopback proxy is for a loopback test setup only.
        if proxy.scheme() != "https" && secure_url(&self.config.public_api)?.scheme() == "https" {
            return Err(ProviderError::Malformed("the proxy URL does not use https"));
        }
        Ok(info)
    }

    fn jupyter(&self, connection: &ConnectionInfo) -> Result<JupyterClient, ProviderError> {
        JupyterClient::new(self.proxy.clone(), connection, &self.config)
    }
}
