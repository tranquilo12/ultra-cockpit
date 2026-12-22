//! Capability-separated client for Google Compute Engine (REST v1) and GCS receipt checks.
//!
//! Enforces Phase 1 safety invariants before sending any `instances.insert` request:
//! - Only `STANDARD` provisioning model is accepted.
//! - `scheduling.maxRunDuration` uses `{ "seconds": "<ttl_s>" }` with `instanceTerminationAction: "DELETE"`.
//! - `disks[0].autoDelete` is always `true`.
//! - Bootstrap startup script must match `spec.bootstrap_sha256` and stay `<= 256 KiB`.
//! - Uses `requestId` UUIDv4 for idempotency on `insert` and `delete`.
//! - Separate HTTP connection pool, `no_proxy()`, no redirects, and zero bearer token logging.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;

use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use ultra_domain::{GceBuildSpec, GceProvisioningModel, PHASE1_GCE_MACHINE_TYPE, PHASE1_GCE_MIN_TTL_S, PHASE1_GCE_MAX_TTL_S};

use crate::error::ProviderError;
use crate::secret::SecretToken;

/// Google's documented inline metadata startup script limit (256 KiB).
pub const MAX_STARTUP_SCRIPT_BYTES: usize = 256 * 1024;
/// Maximum JSON manifest body read from GCS (64 KiB).
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// Hard ceiling on paginated GCE list calls (fail closed if exceeded).
const MAX_LIST_PAGES: usize = 50;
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
    pub lease_id: String,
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
    pub labels: BTreeMap<String, String>,
}

impl GceInstanceInfo {
    /// Strict ownership check before adopting an instance or issuing a delete.
    pub fn is_owned_by(&self, lease_id: &str, build_id: &str) -> bool {
        self.labels.get("managed-by").map(String::as_str) == Some("ultra-cockpit")
            && self.labels.get("ultra-lease-id").map(String::as_str)
                == Some(lease_id.to_ascii_lowercase().as_str())
            && self.labels.get("build-id").map(String::as_str)
                == Some(build_id.to_ascii_lowercase().as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GceInsertOpInfo {
    pub name: String,
    pub client_operation_id: Option<String>,
    pub state: GceOperationState,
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

    fn list_insert_operations(
        &self,
        bearer: &SecretToken,
        project: &str,
        zone: &str,
        instance_name: &str,
    ) -> impl Future<Output = Result<Vec<GceInsertOpInfo>, ProviderError>> + Send;

    fn gcs_object_exists(
        &self,
        bearer: &SecretToken,
        gs_uri: &str,
    ) -> impl Future<Output = Result<bool, ProviderError>> + Send;

    fn gcs_download_json(
        &self,
        bearer: &SecretToken,
        gs_uri: &str,
    ) -> impl Future<Output = Result<Option<Value>, ProviderError>> + Send;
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

fn parse_operation_state(v: &Value) -> Result<GceOperationState, ProviderError> {
    let Some(obj) = v.as_object() else {
        return Err(ProviderError::Malformed("operation entry not object"));
    };
    match obj.get("status").and_then(Value::as_str) {
        Some("PENDING") | Some("RUNNING") => Ok(GceOperationState::Pending),
        Some("DONE") => match obj.get("error") {
            None | Some(Value::Null) => Ok(GceOperationState::DoneOk),
            Some(Value::Object(err_obj)) => {
                let Some(errs) = err_obj.get("errors").and_then(Value::as_array) else {
                    return Err(ProviderError::Malformed("malformed operation error"));
                };
                if errs.is_empty() {
                    return Err(ProviderError::Malformed("malformed operation error"));
                }
                let mut first_code: Option<String> = None;
                for entry in errs {
                    let Some(eobj) = entry.as_object() else {
                        return Err(ProviderError::Malformed("malformed operation error"));
                    };
                    let Some(code) = eobj
                        .get("code")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        return Err(ProviderError::Malformed("malformed operation error"));
                    };
                    if first_code.is_none() {
                        first_code = Some(code.to_string());
                    }
                }
                Ok(GceOperationState::DoneError {
                    message: first_code.unwrap_or_default(),
                })
            }
            Some(_) => Err(ProviderError::Malformed("operation error not object")),
        },
        _ => Err(ProviderError::Malformed("invalid operation status")),
    }
}

fn parse_instance_info(v: &Value) -> Result<GceInstanceInfo, ProviderError> {
    let Some(obj) = v.as_object() else {
        return Err(ProviderError::Malformed("instance entry not object"));
    };
    let Some(name) = obj
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return Err(ProviderError::Malformed("instance entry missing name"));
    };
    let numeric_id = match obj.get("id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ProviderError::Malformed("instance id invalid"));
            }
            Some(s.clone())
        }
        Some(Value::Number(n)) => {
            let Some(u) = n.as_u64() else {
                return Err(ProviderError::Malformed("instance id invalid"));
            };
            Some(u.to_string())
        }
        Some(_) => return Err(ProviderError::Malformed("instance id invalid")),
    };
    let labels = match obj.get("labels") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(Value::Object(lobj)) => lobj
            .iter()
            .filter_map(|(k, val)| val.as_str().map(|s| (k.clone(), s.to_string())))
            .collect(),
        Some(_) => return Err(ProviderError::Malformed("instance labels not object")),
    };
    Ok(GceInstanceInfo {
        name: name.to_string(),
        numeric_id,
        status: obj
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("UNKNOWN")
            .to_string(),
        labels,
    })
}

fn parse_next_page_token(
    obj: &serde_json::Map<String, Value>,
    err_label: &'static str,
) -> Result<Option<String>, ProviderError> {
    match obj.get("nextPageToken") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(ProviderError::Malformed(err_label)),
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
            "ultra-lease-id": req.lease_id.to_ascii_lowercase(),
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
        if req.spec.machine_type != PHASE1_GCE_MACHINE_TYPE {
            return Err(ProviderError::InvalidArgument(
                "only e2-standard-8 machine type is permitted in Phase 1",
            ));
        }
        if req.ttl_s < PHASE1_GCE_MIN_TTL_S || req.ttl_s > PHASE1_GCE_MAX_TTL_S {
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
        let info = parse_instance_info(&v)?;
        if info.name != name {
            return Err(ProviderError::Malformed("instance response name mismatch"));
        }
        Ok(Some(info))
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
        let Some(resp_name) = v
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err(ProviderError::Malformed("operation JSON missing name"));
        };
        if short_op_name(resp_name) != short_op_name(op_name) {
            return Err(ProviderError::Malformed("operation response name mismatch"));
        }
        parse_operation_state(&v)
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
        let mut out = Vec::new();
        let mut page_token: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let mut req = self
                .base_req(bearer, Method::GET, &url)
                .query(&[("filter", "labels.managed-by=ultra-cockpit")]);
            if let Some(ref tok) = page_token {
                req = req.query(&[("pageToken", tok.as_str())]);
            }
            let resp = req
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
            let Some(obj) = v.as_object() else {
                return Err(ProviderError::Malformed("instances list not object"));
            };
            if let Some(items_val) = obj.get("items") {
                let Some(arr) = items_val.as_array() else {
                    return Err(ProviderError::Malformed("instances items not array"));
                };
                for item in arr {
                    out.push(parse_instance_info(item)?);
                }
            }
            match parse_next_page_token(obj, "instances nextPageToken not string")? {
                Some(next) => page_token = Some(next),
                None => return Ok(out),
            }
        }
        Err(ProviderError::Malformed("too many instance pages"))
    }

    async fn list_insert_operations(
        &self,
        bearer: &SecretToken,
        project: &str,
        zone: &str,
        instance_name: &str,
    ) -> Result<Vec<GceInsertOpInfo>, ProviderError> {
        let url = format!(
            "{}/compute/v1/projects/{project}/zones/{zone}/operations",
            self.config.compute_base_url.trim_end_matches('/')
        );
        let suffix = format!("/instances/{instance_name}");
        let mut out = Vec::new();
        let mut page_token: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let mut req = self
                .base_req(bearer, Method::GET, &url)
                .query(&[("filter", "operationType=\"insert\"")]);
            if let Some(ref tok) = page_token {
                req = req.query(&[("pageToken", tok.as_str())]);
            }
            let resp = req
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
                .map_err(|_| ProviderError::Malformed("operations list JSON"))?;
            let Some(obj) = v.as_object() else {
                return Err(ProviderError::Malformed("operations list not object"));
            };
            if let Some(items_val) = obj.get("items") {
                let Some(arr) = items_val.as_array() else {
                    return Err(ProviderError::Malformed("operations items not array"));
                };
                for item in arr {
                    let Some(item_obj) = item.as_object() else {
                        return Err(ProviderError::Malformed("operation entry not object"));
                    };
                    let Some(name) = item_obj
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                    else {
                        return Err(ProviderError::Malformed("operation entry missing name"));
                    };
                    let Some(target) = item_obj.get("targetLink").and_then(Value::as_str) else {
                        return Err(ProviderError::Malformed(
                            "operation entry missing targetLink",
                        ));
                    };
                    if target.ends_with(&suffix) {
                        let client_operation_id = match item_obj.get("clientOperationId") {
                            None | Some(Value::Null) => None,
                            Some(Value::String(s)) if s.is_empty() => None,
                            Some(Value::String(s)) => Some(s.clone()),
                            Some(_) => {
                                return Err(ProviderError::Malformed(
                                    "operation clientOperationId not string",
                                ));
                            }
                        };
                        out.push(GceInsertOpInfo {
                            name: name.to_string(),
                            client_operation_id,
                            state: parse_operation_state(item)?,
                        });
                    }
                }
            }
            match parse_next_page_token(obj, "operations nextPageToken not string")? {
                Some(next) => page_token = Some(next),
                None => return Ok(out),
            }
        }
        Err(ProviderError::Malformed("too many operation pages"))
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

    async fn gcs_download_json(
        &self,
        bearer: &SecretToken,
        gs_uri: &str,
    ) -> Result<Option<Value>, ProviderError> {
        let (bucket, object) = parse_gs_uri(gs_uri)?;
        let url = format!(
            "{}/storage/v1/b/{}/o/{}?alt=media",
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
        let body = resp
            .bytes()
            .await
            .map_err(|_| ProviderError::Transport)?;
        if body.len() > MAX_MANIFEST_BYTES {
            return Err(ProviderError::Malformed("GCS manifest exceeds 64 KiB"));
        }
        let v: Value = serde_json::from_slice(&body)
            .map_err(|_| ProviderError::Malformed("GCS manifest JSON"))?;
        if !v.is_object() {
            return Err(ProviderError::Malformed("GCS manifest not object"));
        }
        Ok(Some(v))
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
