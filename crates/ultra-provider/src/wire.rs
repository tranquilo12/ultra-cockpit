//! Parsers for the provider replies. A reply that a parser does not understand is an error.
//!
//! The replies use ProtoJSON, which omits a field that holds its default value.

use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value};
use ultra_domain::{HardwareSpecKey, ceil_rate_to_mcu_h, floor_cu_to_mcu};

use crate::error::ProviderError;
use crate::http::rpc_status;
use crate::resource::{operation_name, runtime_name};
use crate::rfc3339;
use crate::secret::SecretProxyToken;
use crate::types::{
    ConnectionInfo, CreateOutcome, OperationState, RuntimeResource, RuntimeSpecOption,
    Subscription, UsageReading,
};

/// Anti-JSON-hijacking prefix of the Colab front end.
const XSSI_PREFIX: &[u8] = b")]}'\n";
/// RPC statuses of a 400 or 403 reply that prove the provider created nothing.
const NON_CREATING: [&str; 4] = [
    "INVALID_ARGUMENT",
    "PERMISSION_DENIED",
    "RESOURCE_EXHAUSTED",
    "FAILED_PRECONDITION",
];

fn decode<'a, T: Deserialize<'a>>(body: &'a [u8], what: &'static str) -> Result<T, ProviderError> {
    serde_json::from_slice(body).map_err(|_| ProviderError::Malformed(what))
}

pub(crate) fn usage(body: &[u8]) -> Result<UsageReading, ProviderError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct CcuInfo {
        current_balance: f64,
        consumption_rate_hourly: f64,
        assignments_count: u32,
    }

    let json = body.strip_prefix(XSSI_PREFIX).unwrap_or(body);
    let raw: CcuInfo = decode(json, "usage reading")?;
    let bad = |_| ProviderError::Malformed("usage value is negative or not finite");
    Ok(UsageReading {
        balance_mcu: floor_cu_to_mcu(raw.current_balance).map_err(bad)?,
        rate_mcu_h: ceil_rate_to_mcu_h(raw.consumption_rate_hourly).map_err(bad)?,
        assignments_count: raw.assignments_count,
    })
}

fn label(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_. +:-".contains(&b))
}

pub(crate) fn subscription(body: &[u8]) -> Result<Subscription, ProviderError> {
    #[derive(Deserialize)]
    struct Reply {
        tier: String,
    }

    let reply: Reply = decode(body, "subscription")?;
    if !label(&reply.tier) {
        return Err(ProviderError::Malformed("subscription tier"));
    }
    let display = reply
        .tier
        .strip_prefix("SUBSCRIPTION_TIER_")
        .unwrap_or(&reply.tier)
        .to_string();
    Ok(Subscription {
        display_tier: display,
        tier: reply.tier,
    })
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SpecKey {
    variant: Option<String>,
    accelerator: Option<String>,
    shape: Option<String>,
}

/// Keep the provider text. An omitted field gets the name of its default value.
fn spec_key(raw: SpecKey) -> Result<HardwareSpecKey, ProviderError> {
    let part = |value: Option<String>, default: &str| {
        let value = value
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| default.to_string());
        if label(&value) {
            Ok(value)
        } else {
            Err(ProviderError::Malformed("runtime specification"))
        }
    };
    Ok(HardwareSpecKey {
        variant: part(raw.variant, "VARIANT_UNSPECIFIED")?,
        accelerator: part(raw.accelerator, "NONE")?,
        shape: part(raw.shape, "SHAPE_UNSPECIFIED")?,
    })
}

/// The fields of a runtime that carry no secret.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Runtime {
    name: String,
    #[serde(default)]
    runtime_spec: Option<SpecKey>,
    #[serde(default)]
    version: Option<String>,
}

impl Runtime {
    fn resource(self) -> Result<RuntimeResource, ProviderError> {
        runtime_name(&self.name).map_err(|_| ProviderError::Malformed("runtime name"))?;
        Ok(RuntimeResource {
            spec: spec_key(self.runtime_spec.unwrap_or_default())?,
            version: self.version.filter(|v| !v.is_empty()),
            name: self.name,
        })
    }
}

/// One runtime that must have the requested name.
pub(crate) fn runtime(body: &[u8], expected: &str) -> Result<RuntimeResource, ProviderError> {
    let runtime: Runtime = decode(body, "runtime")?;
    if runtime.name != expected {
        return Err(ProviderError::Malformed("reply names a different runtime"));
    }
    runtime.resource()
}

pub(crate) struct Page<T> {
    pub items: Vec<T>,
    pub next_token: Option<String>,
}

/// A list page holds `key`, `nextPageToken`, both or neither. `{}` is an empty last page.
///
/// `error` always fails the page. `strict` also refuses every other field, such as
/// `unreachable`, because an inventory must be complete.
fn page(body: &[u8], key: &str, strict: bool) -> Result<Page<Value>, ProviderError> {
    const BAD: ProviderError = ProviderError::Malformed("list page");
    let mut object: Map<String, Value> = decode(body, "list page")?;
    let items = object.remove(key);
    let token = object.remove("nextPageToken");
    let listed = items.is_some() || token.is_some();
    if object.contains_key("error") || (!object.is_empty() && (strict || !listed)) {
        return Err(BAD);
    }
    let items = match items {
        Some(Value::Array(items)) => items,
        Some(_) => return Err(BAD),
        None => Vec::new(),
    };
    let next_token = match token {
        Some(Value::String(token)) => Some(token).filter(|t| !t.is_empty()),
        Some(_) => return Err(BAD),
        None => None,
    };
    Ok(Page { items, next_token })
}

pub(crate) fn runtimes_page(body: &[u8]) -> Result<Page<RuntimeResource>, ProviderError> {
    let page = page(body, "runtimes", true)?;
    let items = page
        .items
        .into_iter()
        .map(|item| {
            serde_json::from_value::<Runtime>(item)
                .map_err(|_| ProviderError::Malformed("runtime"))?
                .resource()
        })
        .collect::<Result<_, _>>()?;
    Ok(Page {
        items,
        next_token: page.next_token,
    })
}

pub(crate) fn runtime_specs_page(body: &[u8]) -> Result<Page<RuntimeSpecOption>, ProviderError> {
    #[derive(Deserialize)]
    struct Row {
        key: SpecKey,
        #[serde(default)]
        eligible: bool,
    }

    let page = page(body, "runtimeSpecs", false)?;
    let items = page
        .items
        .into_iter()
        .map(|item| {
            let row: Row = serde_json::from_value(item)
                .map_err(|_| ProviderError::Malformed("runtime specification"))?;
            Ok(RuntimeSpecOption {
                key: spec_key(row.key)?,
                eligible: row.eligible,
            })
        })
        .collect::<Result<_, ProviderError>>()?;
    Ok(Page {
        items,
        next_token: page.next_token,
    })
}

/// Classify the reply to a create request for `runtimes/{runtime_id}`.
pub(crate) fn create_outcome(
    status: StatusCode,
    body: Result<&[u8], &ProviderError>,
    runtime_id: &str,
) -> CreateOutcome {
    let rpc = body.ok().and_then(rpc_status);
    let ambiguous = |reason: String| CreateOutcome::Ambiguous {
        reason,
        http_status: Some(status.as_u16()),
        rpc_status: rpc.clone(),
    };
    if status == StatusCode::CONFLICT {
        return CreateOutcome::AlreadyExists;
    }
    let body = match body {
        Ok(body) => body,
        Err(error) => return ambiguous(format!("HTTP {}: {error}", status.as_u16())),
    };
    if matches!(status, StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN)
        && let Some(reason) = rpc.clone().filter(|s| NON_CREATING.contains(&s.as_str()))
    {
        return CreateOutcome::DefiniteNonCreatingRefusal {
            status: status.as_u16(),
            reason,
        };
    }
    if !status.is_success() {
        return ambiguous(format!("HTTP {}", status.as_u16()));
    }
    let expected = format!("runtimes/{runtime_id}");
    let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if operation_name(name).is_ok() {
        return CreateOutcome::OperationStarted {
            operation_name: name.to_string(),
            runtime_name: expected,
        };
    }
    if value.get("runtimeSpec").is_some_and(Value::is_object) {
        return match runtime(body, &expected) {
            Ok(resource) => CreateOutcome::ImmediateRuntime(resource),
            Err(error) => ambiguous(error.to_string()),
        };
    }
    ambiguous("the success reply names no operation and no runtime".into())
}

/// The reply must be about the operation `expected`.
pub(crate) fn operation(body: &[u8], expected: &str) -> Result<OperationState, ProviderError> {
    #[derive(Deserialize)]
    struct Operation {
        name: String,
        #[serde(default)]
        done: bool,
        #[serde(default)]
        error: Option<Status>,
        #[serde(default)]
        response: Option<Value>,
    }
    // The message is not read: it can hold any text.
    #[derive(Deserialize)]
    struct Status {
        #[serde(default)]
        code: i32,
    }

    let operation: Operation = decode(body, "operation")?;
    // A failure of another operation proves nothing about this one.
    if operation.name != expected {
        return Err(ProviderError::Malformed("operation name mismatch"));
    }
    if !operation.done {
        return Ok(OperationState::Pending);
    }
    if let Some(error) = operation.error {
        return Ok(OperationState::Failed { code: error.code });
    }
    // The response can carry connection information. Only the safe fields are read.
    let resource = operation
        .response
        .and_then(|value| serde_json::from_value::<Runtime>(value).ok())
        .and_then(|runtime| runtime.resource().ok());
    Ok(OperationState::Succeeded(resource))
}

pub(crate) fn connection_info(
    body: &[u8],
    expected: &str,
) -> Result<ConnectionInfo, ProviderError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Reply {
        name: String,
        #[serde(default)]
        version: Option<String>,
        connection_info: Connection,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Connection {
        url: String,
        token: String,
        expire_time: String,
        #[serde(default)]
        endpoint: Option<String>,
    }

    let reply: Reply = decode(body, "connection information")?;
    if reply.name != expected {
        return Err(ProviderError::Malformed("reply names a different runtime"));
    }
    let connection = reply.connection_info;
    let expire_wall_s = rfc3339::parse(&connection.expire_time, false)
        .ok_or(ProviderError::Malformed("expireTime"))?;
    if connection.url.is_empty() || connection.token.is_empty() {
        return Err(ProviderError::Malformed("connection information"));
    }
    Ok(ConnectionInfo {
        url: connection.url,
        token: SecretProxyToken::new(connection.token),
        expire_time: connection.expire_time,
        expire_wall_s,
        endpoint: connection.endpoint.filter(|e| !e.is_empty()),
        runtime_version: reply.version.filter(|v| !v.is_empty()),
    })
}

#[cfg(test)]
mod tests {
    use ultra_domain::MilliCu;

    use super::*;

    const SUBSCRIPTION: &[u8] = include_bytes!("../fixtures/subscription.json");
    const RUNTIME_SPECS: &[u8] = include_bytes!("../fixtures/runtimespecs.json");
    const PAGE_1: &[u8] = include_bytes!("../fixtures/runtimes_page1.json");
    const PAGE_2: &[u8] = include_bytes!("../fixtures/runtimes_page2.json");
    const CREATE_LRO: &[u8] = include_bytes!("../fixtures/runtime_create_lro.json");
    const OPERATION_DONE: &[u8] = include_bytes!("../fixtures/operation_done.json");
    const CCU_INFO: &[u8] = include_bytes!("../fixtures/ccu_info.txt");
    const CONNECTION: &[u8] = include_bytes!("../fixtures/connection_info.json");
    const ID: &str = "uc-0123456789abcdef0123456789abcdef";

    #[test]
    fn usage_fixture_strips_the_prefix_and_rounds_toward_safety() {
        assert!(CCU_INFO.starts_with(XSSI_PREFIX));
        let reading = usage(CCU_INFO).unwrap();
        assert_eq!(reading.balance_mcu, MilliCu(742_501));
        assert_eq!(reading.rate_mcu_h, MilliCu(12_882));
        assert_eq!(reading.assignments_count, 1);
    }

    #[test]
    fn usage_rejects_values_that_are_not_safe() {
        for body in [
            r#"{"currentBalance":-1,"consumptionRateHourly":1,"assignmentsCount":0}"#,
            r#"{"currentBalance":1,"consumptionRateHourly":-0.001,"assignmentsCount":0}"#,
            r#"{"currentBalance":1,"consumptionRateHourly":1,"assignmentsCount":-1}"#,
            r#"{"currentBalance":1,"consumptionRateHourly":1,"assignmentsCount":0.5}"#,
            r#"{"currentBalance":NaN,"consumptionRateHourly":1,"assignmentsCount":0}"#,
            r#"{"currentBalance":1e999,"consumptionRateHourly":1,"assignmentsCount":0}"#,
            r#"{"currentBalance":"1","consumptionRateHourly":1,"assignmentsCount":0}"#,
            r#"{"currentBalance":1,"assignmentsCount":0}"#,
            "<html>sign in</html>",
            "",
        ] {
            assert!(usage(body.as_bytes()).is_err(), "{body}");
        }
    }

    #[test]
    fn subscription_fixture_has_a_display_tier() {
        let parsed = subscription(SUBSCRIPTION).unwrap();
        assert_eq!(parsed.tier, "SUBSCRIPTION_TIER_PRO_PLUS");
        assert_eq!(parsed.display_tier, "PRO_PLUS");
        assert!(subscription(b"{}").is_err());
    }

    #[test]
    fn runtime_spec_fixture_keeps_unknown_and_ineligible_hardware() {
        let page = runtime_specs_page(RUNTIME_SPECS).unwrap();
        let rows: Vec<_> = page
            .items
            .iter()
            .map(|row| (row.key.canonical_key(), row.eligible))
            .collect();
        assert_eq!(
            rows,
            [
                ("VARIANT_GPU/L4/SHAPE_STANDARD".to_string(), true),
                ("VARIANT_GPU/A100/SHAPE_HIGHMEM".to_string(), true),
                ("VARIANT_GPU/H100/SHAPE_STANDARD".to_string(), false),
                ("VARIANT_TPU/V6E1/SHAPE_STANDARD".to_string(), false),
            ]
        );
    }

    #[test]
    fn runtime_page_fixtures_chain_and_default_omitted_fields() {
        let first = runtimes_page(PAGE_1).unwrap();
        assert_eq!(first.next_token.as_deref(), Some("synthetic-page-2"));
        assert_eq!(first.items[0].name, format!("runtimes/{ID}"));
        assert_eq!(first.items[0].version.as_deref(), Some("2026.11"));
        let second = runtimes_page(PAGE_2).unwrap();
        assert_eq!(second.next_token, None);
        assert_eq!(
            second.items[0].spec.canonical_key(),
            "VARIANT_CPU/NONE/SHAPE_UNSPECIFIED"
        );
    }

    #[test]
    fn only_a_known_page_shape_is_a_complete_page() {
        let empty = runtimes_page(b"{}").unwrap();
        assert!(empty.items.is_empty() && empty.next_token.is_none());
        for body in [
            r#"{"error":{"code":500}}"#,
            r#"{"runtimes":[],"error":{}}"#,
            r#"{"unreachable":["x"]}"#,
            r#"{"runtimes":null}"#,
            r#"{"runtimes":[{}]}"#,
            r#"{"runtimes":[{"name":"elsewhere/a"}]}"#,
            r#"{"nextPageToken":7}"#,
            "[]",
            "",
        ] {
            assert!(runtimes_page(body.as_bytes()).is_err(), "{body}");
        }
    }

    #[test]
    fn only_the_catalogue_tolerates_a_new_field_beside_its_list() {
        assert!(runtime_specs_page(br#"{"runtimeSpecs":[],"newField":true}"#).is_ok());
        assert!(runtimes_page(br#"{"runtimes":[],"newField":true}"#).is_err());
        for body in [r#"{"newField":true}"#, r#"{"runtimeSpecs":[],"error":{}}"#] {
            assert!(runtime_specs_page(body.as_bytes()).is_err(), "{body}");
        }
    }

    #[test]
    fn create_fixture_starts_an_operation() {
        assert_eq!(
            create_outcome(StatusCode::OK, Ok(CREATE_LRO), ID),
            CreateOutcome::OperationStarted {
                operation_name: "operations/synthetic-create-0001".into(),
                runtime_name: format!("runtimes/{ID}"),
            }
        );
        let created = "operations/synthetic-create-0001";
        assert_eq!(
            operation(CREATE_LRO, created).unwrap(),
            OperationState::Pending
        );
    }

    #[test]
    fn operation_fixture_succeeds_with_a_runtime() {
        let done = "operations/synthetic-create-0001";
        let OperationState::Succeeded(Some(resource)) = operation(OPERATION_DONE, done).unwrap()
        else {
            panic!("expected a runtime");
        };
        assert_eq!(resource.name, format!("runtimes/{ID}"));
        let failed = br#"{"name":"operations/a","done":true,"error":{"code":8,"message":"full"}}"#;
        assert_eq!(
            operation(failed, "operations/a"),
            Ok(OperationState::Failed { code: 8 })
        );
        assert!(operation(b"{}", "operations/a").is_err());
    }

    #[test]
    fn a_capacity_failure_of_another_operation_is_an_error() {
        // A valid name, and a failure that would release a lease.
        let other = br#"{"name":"operations/b","done":true,"error":{"code":8}}"#;
        assert_eq!(
            operation(other, "operations/a"),
            Err(ProviderError::Malformed("operation name mismatch"))
        );
    }

    #[test]
    fn connection_fixture_uses_the_google_field_names() {
        let name = format!("runtimes/{ID}");
        let info = connection_info(CONNECTION, &name).unwrap();
        assert_eq!(info.url, "https://synthetic-runtime.example.invalid");
        assert_eq!(info.token.expose(), "synthetic-proxy-token");
        assert_eq!(info.expire_wall_s, 1_797_427_845);
        assert_eq!(info.endpoint.as_deref(), Some("synthetic-endpoint-1"));
        assert_eq!(info.runtime_version.as_deref(), Some("2026.11"));
        assert!(connection_info(CONNECTION, "runtimes/other").is_err());
        let renamed = String::from_utf8(CONNECTION.to_vec())
            .unwrap()
            .replace("expireTime", "tokenExpiresTime");
        assert!(connection_info(renamed.as_bytes(), &name).is_err());
    }

    #[test]
    fn a_create_reply_that_names_another_runtime_is_ambiguous() {
        let body = br#"{"name":"runtimes/other","runtimeSpec":{}}"#;
        assert!(matches!(
            create_outcome(StatusCode::OK, Ok(body), ID),
            CreateOutcome::Ambiguous { .. }
        ));
    }
}
