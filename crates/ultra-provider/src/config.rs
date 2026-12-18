//! Endpoint bases and time limits.

use std::time::Duration;

use reqwest::Url;

use crate::error::ProviderError;

/// Longest permitted TCP and TLS setup time.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Longest permitted time for one request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
/// Longest permitted time for a cold runtime proxy operation (such as `POST /api/kernels`).
pub const PROXY_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Base URLs of the four Google surfaces. Tests point them at a loopback server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointConfig {
    /// OpenID Connect `userinfo`.
    pub identity: String,
    /// The Colab front end, which serves `ccu-info`.
    pub colab: String,
    /// The Colaboratory public API.
    pub public_api: String,
    /// The OAuth token endpoint.
    pub oauth: String,
    /// A value above [`CONNECT_TIMEOUT`] has no effect.
    pub connect_timeout: Duration,
    /// A value above [`REQUEST_TIMEOUT`] has no effect.
    pub request_timeout: Duration,
}

impl Default for EndpointConfig {
    fn default() -> Self {
        Self {
            identity: "https://openidconnect.googleapis.com".into(),
            colab: "https://colab.research.google.com".into(),
            public_api: "https://colaboratory.googleapis.com".into(),
            oauth: "https://oauth2.googleapis.com".into(),
            connect_timeout: CONNECT_TIMEOUT,
            request_timeout: REQUEST_TIMEOUT,
        }
    }
}

impl EndpointConfig {
    pub(crate) fn validate(&self) -> Result<(), ProviderError> {
        for base in [&self.identity, &self.colab, &self.public_api, &self.oauth] {
            secure_url(base)?;
        }
        Ok(())
    }

    pub(crate) fn connect_timeout(&self) -> Duration {
        self.connect_timeout.min(CONNECT_TIMEOUT)
    }

    pub(crate) fn request_timeout(&self) -> Duration {
        self.request_timeout.min(REQUEST_TIMEOUT)
    }

    /// Bounded timeout for runtime proxy operations that may wait on cold kernel startup.
    /// When a test shortens `request_timeout` below [`REQUEST_TIMEOUT`], keep that short limit.
    pub(crate) fn proxy_request_timeout(&self) -> Duration {
        if self.request_timeout < REQUEST_TIMEOUT {
            self.request_timeout
        } else {
            PROXY_REQUEST_TIMEOUT
        }
    }
}

/// Join a base URL and an absolute path.
pub(crate) fn join(base: &str, path: &str) -> String {
    format!("{}{path}", base.trim_end_matches('/'))
}

/// Accept `https`, or `http` to a loopback host. A credential never goes in plain text elsewhere.
pub(crate) fn secure_url(text: &str) -> Result<Url, ProviderError> {
    let url = Url::parse(text).map_err(|_| ProviderError::InvalidArgument("URL is not valid"))?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    if !scheme_ok
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ProviderError::InvalidArgument(
            "URL must use https without user information",
        ));
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_the_google_hosts_with_bounded_timeouts() {
        let config = EndpointConfig::default();
        assert_eq!(config.identity, "https://openidconnect.googleapis.com");
        assert_eq!(config.colab, "https://colab.research.google.com");
        assert_eq!(config.public_api, "https://colaboratory.googleapis.com");
        assert_eq!(config.oauth, "https://oauth2.googleapis.com");
        assert_eq!(config.connect_timeout(), Duration::from_secs(3));
        assert_eq!(config.request_timeout(), Duration::from_secs(8));
        assert_eq!(config.validate(), Ok(()));
    }

    #[test]
    fn an_override_can_shorten_a_timeout_and_cannot_extend_it() {
        let config = EndpointConfig {
            connect_timeout: Duration::from_secs(60),
            request_timeout: Duration::from_millis(100),
            ..EndpointConfig::default()
        };
        assert_eq!(config.connect_timeout(), CONNECT_TIMEOUT);
        assert_eq!(config.request_timeout(), Duration::from_millis(100));
    }

    #[test]
    fn plain_http_is_for_loopback_only() {
        assert!(secure_url("http://127.0.0.1:5000/x").is_ok());
        assert!(secure_url("http://[::1]:5000").is_ok());
        assert!(secure_url("https://example.invalid").is_ok());
        for bad in [
            "http://example.invalid",
            "http://127.0.0.1.example.invalid",
            "https://user:pw@example.invalid",
            "ftp://127.0.0.1",
            "not a url",
        ] {
            assert!(secure_url(bad).is_err(), "{bad}");
        }
    }
}
