//! Capability-separated client for Google Compute Engine (REST v1) and GCS receipt checks.
//!
//! Enforces Phase 1 safety invariants before sending any `instances.insert` request:
//! - Only `STANDARD` provisioning model is accepted.
//! - `scheduling.maxRunDuration` uses `{ "seconds": "<ttl_s>" }` with `instanceTerminationAction: "DELETE"`.
//! - `disks[0].autoDelete` is always `true`.
//! - Bootstrap startup script must match `spec.bootstrap_sha256` and stay `<= 256 KiB`.
//! - Uses `requestId` UUIDv4 for idempotency on `insert` and `delete`.
//! - Separate HTTP connection pool, `no_proxy()`, no redirects, and zero bearer token logging.

use std::future::Future;
use std::time::Duration;

use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ultra_domain::{GceBuildSpec, GceProvisioningModel};

use crate::error::ProviderError;
use crate::secret::SecretToken;

/// Google's documented inline metadata startup script limit (256 KiB).
pub const MAX_STARTUP_SCRIPT_BYTES: usize = 256 * 1024;
pub const DEFAULT_COMPUTE_BASE_URL: &str = "https://compute.googleapis.com";
pub const DEFAULT_STORAGE_BASE_URL: &str = "https://storage.googleapis.com";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GceEndpointConfig {
    pub compute_base_url: String,
    pub storage_base_url: String,
    pub request_timeout: Duration,
}

impl Default for GceEndpointConfig {
    fn default() -> Self {
        Self {
            compute_base_url: DEFAULT_COMPUTE_BASE_URL.into(),
            storage_base_url: DEFAULT_STORAGE_BASE_URL.into(),
            request_timeout: Duration::from_secs(20),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GceInsertRequest {
    pub request_uuid: String,
    pub instance_name: String,
    pub build_id: String,
    pub ttl_s: u64,
    pub spec: GceBuildSpec,
    pub bootstrap_script: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GceInsertOutcome {
    Accepted {
        operation_name: String,
    },
    AlreadyExists,
    DefiniteNonCreatingRefusal {
        status: u16,
        reason: String,
    },
    Ambiguous {
        reason: String,
        http_status: Option<u16>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GceInstanceInfo {
    pub name: String,
    pub numeric_id: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GceOperationState {
    Pending,
    DoneOk,
    DoneError { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GceDeleteOutcome {
    Accepted { operation_name: Option<String> },
    NotFound,
}

pub trait GceProvisioner: Send + Sync {
    fn insert_instance(
        &self,
        bearer: &SecretToken,
        req: &GceInsertRequest,
    ) -> impl Future<Output = Result<GceInsertOutcome, ProviderError>> + Send;
}

pub trait GceObserver: Send + Sync {
    fn get_instance(
        &self,
        bearer: &SecretToken,
        project: &str,
        zone: &str,
        name: &str,
    ) -> impl Future<Output = Result<Option<GceInstanceInfo>, ProviderError>> + Send;

    fn get_zone_operation(
        &self,
        bearer: &SecretToken,
        project: &str,
        zone: &str,
        op_name: &str,
    ) -> impl Future<Output = Result<GceOperationState, ProviderError>> + Send;

    fn list_managed_instances(
        &self,
        bearer: &SecretToken,
        project: &str,
        zone: &str,
    ) -> impl Future<Output = Result<Vec<GceInstanceInfo>, ProviderError>> + Send;

    fn gcs_object_exists(
        &self,
        bearer: &SecretToken,
        gs_uri: &str,
    ) -> impl Future<Output = Result<bool, ProviderError>> + Send;
}

pub trait GceTerminator: Send + Sync {
    fn delete_instance(
        &self,
        bearer: &SecretToken,
        project: &str,
        zone: &str,
        name: &str,
        request_uuid: &str,
    ) -> impl Future<Output = Result<GceDeleteOutcome, ProviderError>> + Send;
}

#[derive(Debug, Clone)]
pub struct HttpGceClient {
    config: GceEndpointConfig,
    http: Client,
}

impl HttpGceClient {
    pub fn new(config: GceEndpointConfig) -> Result<Self, ProviderError> {
        let http = Client::builder()
            .use_rustls_tls()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(config.request_timeout)
            .build()
            .map_err(|_| ProviderError::ClientBuild)?;
        Ok(Self { config, http })
    }

    pub fn production() -> Result<Self, ProviderError> {
        Self::new(GceEndpointConfig::default())
    }

    fn base_req(&self, bearer: &SecretToken, method: Method, url: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, url)
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {}", bearer.expose()))
    }
}

fn parse_gs_uri(uri: &str) -> Result<(&str, &str), ProviderError> {
    let rest = uri
        .strip_prefix("gs://")
        .ok_or(ProviderError::InvalidArgument("invalid gs:// URI"))?;
    let (bucket, object) = rest
        .split_once('/')
        .ok_or(ProviderError::InvalidArgument("gs:// URI missing object path"))?;
    if bucket.is_empty() || object.is_empty() {
        return Err(ProviderError::InvalidArgument("empty bucket or object"));
    }
    Ok((bucket, object))
}

fn parse_instance_info(v: &Value) -> GceInstanceInfo {
    GceInstanceInfo {
        name: v
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        numeric_id: v.get("id").and_then(|id| {
            id.as_str()
                .map(str::to_string)
                .or_else(|| id.as_u64().map(|n| n.to_string()))
        }),
        status: v
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("UNKNOWN")
            .to_string(),
    }
}

fn short_op_name(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

fn percent_encode_object(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Build the exact GCE REST v1 `instances.insert` JSON payload.
pub fn build_insert_payload(req: &GceInsertRequest, startup_script: &str) -> Value {
    let spec = &req.spec;
    let machine_type_url = format!(
        "zones/{}/machineTypes/{}",
        spec.zone, spec.machine_type
    );
    json!({
        "name": req.instance_name,
        "machineType": machine_type_url,
        "labels": {
            "managed-by": "ultra-cockpit",
            "owner": spec.owner_id.to_ascii_lowercase().replace('/', "-"),
            "build-id": req.build_id.to_ascii_lowercase(),
        },
        "scheduling": {
            "provisioningModel": "STANDARD",
            "automaticRestart": false,
            "onHostMaintenance": "TERMINATE",
            "maxRunDuration": {
                "seconds": req.ttl_s.to_string(),
            },
            "instanceTerminationAction": "DELETE",
        },
        "disks": [{
            "boot": true,
            "autoDelete": true,
            "initializeParams": {
                "sourceImage": spec.vm_image,
                "diskSizeGb": spec.disk_size_gb.to_string(),
            }
        }],
        "networkInterfaces": [{
            "network": spec.network,
            "accessConfigs": [{
                "name": "External NAT",
                "type": "ONE_TO_ONE_NAT"
            }]
        }],
        "serviceAccounts": [{
            "email": spec.service_account,
            "scopes": [
                "https://www.googleapis.com/auth/devstorage.read_write",
                "https://www.googleapis.com/auth/logging.write"
            ]
        }],
        "metadata": {
            "items": [
                { "key": "startup-script", "value": startup_script },
                { "key": "redorca-build-id", "value": req.build_id },
                { "key": "redorca-bundle-uri", "value": spec.bundle_gcs_uri },
                { "key": "redorca-bundle-generation", "value": spec.bundle_generation },
                { "key": "redorca-bundle-sha256", "value": spec.bundle_sha256 },
                { "key": "redorca-output-prefix", "value": spec.output_gcs_prefix },
            ]
        }
    })
}

impl GceProvisioner for HttpGceClient {
    async fn insert_instance(
        &self,
        bearer: &SecretToken,
        req: &GceInsertRequest,
    ) -> Result<GceInsertOutcome, ProviderError> {
        // Pre-flight checks BEFORE any byte leaves the machine.
        if req.spec.provisioning_model != GceProvisioningModel::Standard {
            return Err(ProviderError::InvalidArgument(
                "only STANDARD provisioning model is permitted in Phase 1",
            ));
        }
        if req.ttl_s < 30 || req.ttl_s > 3_600 {
            return Err(ProviderError::InvalidArgument(
                "maxRunDuration ttl_s must be within 30..=3600",
            ));
        }
        if req.bootstrap_script.len() > MAX_STARTUP_SCRIPT_BYTES {
            return Err(ProviderError::InvalidArgument(
                "startup script exceeds 256 KiB GCE limit",
            ));
        }
        let actual_sha = hex::encode(Sha256::digest(&req.bootstrap_script));
        if actual_sha != req.spec.bootstrap_sha256 {
            return Err(ProviderError::InvalidArgument(
                "bootstrap script SHA-256 does not match approved spec",
            ));
        }
        let script_text = std::str::from_utf8(&req.bootstrap_script)
            .map_err(|_| ProviderError::InvalidArgument("bootstrap script is not UTF-8"))?;

        let url = format!(
            "{}/compute/v1/projects/{}/zones/{}/instances?requestId={}",
            self.config.compute_base_url.trim_end_matches('/'),
            req.spec.project_id,
            req.spec.zone,
            req.request_uuid
        );
        let payload = build_insert_payload(req, script_text);

        let resp = match self
            .base_req(bearer, Method::POST, &url)
            .json(&payload)
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => {
                return Ok(GceInsertOutcome::Ambiguous {
                    reason: "transport error during instances.insert".into(),
                    http_status: None,
                });
            }
        };
        let status = resp.status();
        let body_text = resp.text().await.unwrap_or_default();

        if status == StatusCode::CONFLICT {
            return Ok(GceInsertOutcome::AlreadyExists);
        }
        if status.is_success() {
            let v: Value = serde_json::from_str(&body_text).unwrap_or(Value::Null);
            if let Some(op_name) = v.get("name").and_then(Value::as_str) {
                return Ok(GceInsertOutcome::Accepted {
                    operation_name: op_name.to_string(),
                });
            }
            return Ok(GceInsertOutcome::Ambiguous {
                reason: "2xx insert reply missing operation name".into(),
                http_status: Some(status.as_u16()),
            });
        }
        if status.is_client_error() && status != StatusCode::REQUEST_TIMEOUT && status != StatusCode::TOO_MANY_REQUESTS {
            let reason = serde_json::from_str::<Value>(&body_text)
                .ok()
                .and_then(|v| {
                    v.pointer("/error/errors/0/reason")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| format!("HTTP_{}", status.as_u16()));
            return Ok(GceInsertOutcome::DefiniteNonCreatingRefusal {
                status: status.as_u16(),
                reason,
            });
        }
        Ok(GceInsertOutcome::Ambiguous {
            reason: format!("HTTP {}", status.as_u16()),
            http_status: Some(status.as_u16()),
        })
    }
}

impl GceObserver for HttpGceClient {
    async fn get_instance(
        &self,
        bearer: &SecretToken,
        project: &str,
        zone: &str,
        name: &str,
    ) -> Result<Option<GceInstanceInfo>, ProviderError> {
        let url = format!(
            "{}/compute/v1/projects/{project}/zones/{zone}/instances/{name}",
            self.config.compute_base_url.trim_end_matches('/')
        );
        let resp = self
            .base_req(bearer, Method::GET, &url)
            .send()
            .await
            .map_err(|_| ProviderError::Transport)?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if resp.status() == StatusCode::UNAUTHORIZED {
            return Err(ProviderError::Unauthorized);
        }
        if !resp.status().is_success() {
            return Err(ProviderError::Status {
                status: resp.status().as_u16(),
                rpc_status: None,
            });
        }
        let v: Value = resp
            .json()
            .await
            .map_err(|_| ProviderError::Malformed("instance JSON"))?;
        Ok(Some(parse_instance_info(&v)))
    }

    async fn get_zone_operation(
        &self,
        bearer: &SecretToken,
        project: &str,
        zone: &str,
        op_name: &str,
    ) -> Result<GceOperationState, ProviderError> {
        let url = format!(
            "{}/compute/v1/projects/{project}/zones/{zone}/operations/{}",
            self.config.compute_base_url.trim_end_matches('/'),
            short_op_name(op_name)
        );
        let resp = self
            .base_req(bearer, Method::GET, &url)
            .send()
            .await
            .map_err(|_| ProviderError::Transport)?;
        if resp.status() == StatusCode::UNAUTHORIZED {
            return Err(ProviderError::Unauthorized);
        }
        if !resp.status().is_success() {
            return Err(ProviderError::Status {
                status: resp.status().as_u16(),
                rpc_status: None,
            });
        }
        let v: Value = resp
            .json()
            .await
            .map_err(|_| ProviderError::Malformed("operation JSON"))?;
        if v.get("status").and_then(Value::as_str) != Some("DONE") {
            return Ok(GceOperationState::Pending);
        }
        if let Some(errs) = v.pointer("/error/errors").and_then(Value::as_array)
            && !errs.is_empty()
        {
            let msg = errs[0]
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("OPERATION_ERROR")
                .to_string();
            return Ok(GceOperationState::DoneError { message: msg });
        }
        Ok(GceOperationState::DoneOk)
    }

    async fn list_managed_instances(
        &self,
        bearer: &SecretToken,
        project: &str,
        zone: &str,
    ) -> Result<Vec<GceInstanceInfo>, ProviderError> {
        let url = format!(
            "{}/compute/v1/projects/{project}/zones/{zone}/instances",
            self.config.compute_base_url.trim_end_matches('/')
        );
        let resp = self
            .base_req(bearer, Method::GET, &url)
            .query(&[("filter", "labels.managed-by=ultra-cockpit")])
            .send()
            .await
            .map_err(|_| ProviderError::Transport)?;
        if resp.status() == StatusCode::UNAUTHORIZED {
            return Err(ProviderError::Unauthorized);
        }
        if !resp.status().is_success() {
            return Err(ProviderError::Status {
                status: resp.status().as_u16(),
                rpc_status: None,
            });
        }
        let v: Value = resp
            .json()
            .await
            .map_err(|_| ProviderError::Malformed("instances list JSON"))?;
        let items = v
            .get("items")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().map(parse_instance_info).collect())
            .unwrap_or_default();
        Ok(items)
    }

    async fn gcs_object_exists(
        &self,
        bearer: &SecretToken,
        gs_uri: &str,
    ) -> Result<bool, ProviderError> {
        let (bucket, object) = parse_gs_uri(gs_uri)?;
        let url = format!(
            "{}/storage/v1/b/{}/o/{}",
            self.config.storage_base_url.trim_end_matches('/'),
            percent_encode_object(bucket),
            percent_encode_object(object)
        );
        let resp = self
            .base_req(bearer, Method::GET, &url)
            .send()
            .await
            .map_err(|_| ProviderError::Transport)?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        if resp.status() == StatusCode::UNAUTHORIZED {
            return Err(ProviderError::Unauthorized);
        }
        if !resp.status().is_success() {
            return Err(ProviderError::Status {
                status: resp.status().as_u16(),
                rpc_status: None,
            });
        }
        Ok(true)
    }
}

impl GceTerminator for HttpGceClient {
    async fn delete_instance(
        &self,
        bearer: &SecretToken,
        project: &str,
        zone: &str,
        name: &str,
        request_uuid: &str,
    ) -> Result<GceDeleteOutcome, ProviderError> {
        let url = format!(
            "{}/compute/v1/projects/{project}/zones/{zone}/instances/{name}?requestId={request_uuid}",
            self.config.compute_base_url.trim_end_matches('/')
        );
        let resp = self
            .base_req(bearer, Method::DELETE, &url)
            .send()
            .await
            .map_err(|_| ProviderError::Transport)?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(GceDeleteOutcome::NotFound);
        }
        if resp.status() == StatusCode::UNAUTHORIZED {
            return Err(ProviderError::Unauthorized);
        }
        if !resp.status().is_success() {
            return Err(ProviderError::Status {
                status: resp.status().as_u16(),
                rpc_status: None,
            });
        }
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        Ok(GceDeleteOutcome::Accepted {
            operation_name: body.get("name").and_then(Value::as_str).map(str::to_string),
        })
    }
}
