//! Reads of runtimes and paginated lists. No request here returns connection information.

use std::collections::HashSet;

use reqwest::{Client, Method, StatusCode};

use crate::auth::VerifiedSession;
use crate::config::EndpointConfig;
use crate::error::ProviderError;
use crate::http::{public_request, send};
use crate::resource::runtime_name;
use crate::types::RuntimeResource;
use crate::wire::{self, Page};

/// Most pages that one list read follows.
pub(crate) const PAGE_LIMIT: usize = 32;

// Colab v1beta `ListRuntimesResponse` has only `runtimes` (no `nextPageToken`), and Google's
// `fields=` mask rejects unknown top-level fields with 400 INVALID_ARGUMENT.
const LIST_FIELDS: &str = "runtimes(name,runtimeSpec,version)";
const RUNTIME_FIELDS: &str = "name,runtimeSpec,version";

/// Read every page. An error on any page fails the whole list, so a partial list never leaves.
pub(crate) async fn collect_pages<T>(
    client: &Client,
    config: &EndpointConfig,
    session: &VerifiedSession,
    path: &str,
    fields: Option<&str>,
    parse: fn(&[u8]) -> Result<Page<T>, ProviderError>,
) -> Result<Vec<T>, ProviderError> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    let mut token: Option<String> = None;
    for _ in 0..PAGE_LIMIT {
        let mut request = public_request(client, config, session, Method::GET, path)?;
        if let Some(fields) = fields {
            request = request.query(&[("fields", fields)]);
        }
        if let Some(token) = &token {
            request = request.query(&[("pageToken", token)]);
        }
        let page = parse(&send(request).await?.success_body()?)?;
        items.extend(page.items);
        match page.next_token {
            None => return Ok(items),
            Some(next) => {
                if !seen.insert(next.clone()) {
                    return Err(ProviderError::Malformed("a page token repeats"));
                }
                token = Some(next);
            }
        }
    }
    Err(ProviderError::Malformed("the list exceeds the page limit"))
}

pub(crate) async fn list_runtimes(
    client: &Client,
    config: &EndpointConfig,
    session: &VerifiedSession,
) -> Result<Vec<RuntimeResource>, ProviderError> {
    collect_pages(
        client,
        config,
        session,
        "/v1beta/runtimes",
        Some(LIST_FIELDS),
        wire::runtimes_page,
    )
    .await
}

/// `None` is a 404.
pub(crate) async fn get_runtime(
    client: &Client,
    config: &EndpointConfig,
    session: &VerifiedSession,
    name: &str,
) -> Result<Option<RuntimeResource>, ProviderError> {
    let path = format!("/v1beta/{}", runtime_name(name)?);
    let request = public_request(client, config, session, Method::GET, &path)?
        .query(&[("fields", RUNTIME_FIELDS)]);
    let reply = send(request).await?;
    if reply.status == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    wire::runtime(&reply.success_body()?, name).map(Some)
}
