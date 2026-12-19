//! Real automated daemon verifiers for Wave 1 gates (`G10`, `G8`, `G5`, `G6`, `G7`).
//!
//! Every verifier executes real local or Google API checks and records trusted v6 evidence
//! (`TrustedGateSource::DaemonInternal`) only after every assertion passes. No raw API key,
//! OAuth bearer token, signed URL, or ephemeral `auth_tokens/...` value is ever logged or
//! written to the ledger.

use std::time::Duration;

use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use ultra_contract::GateStatus;
use ultra_gates::probes::LocalProbeResult;
use ultra_provider::gate_probes::{
    GCS_HOST, base64_decode, base64_encode, build_gcs_v4_canonical_request,
    build_gcs_v4_string_to_sign, colab_mcp_initialize_and_list, flip_last_hex_char,
    gemini_verify_live_ephemeral_token, hex_encode, percent_encode, sha256_hex,
};
use ultra_store::{GATE_POLICY_REV, GateEvidenceRecord, TrustedGateSource, evidence_hash};
use uuid::Uuid;

use crate::adc::SecretToken;

use crate::collectors::{CollectorConfig, resolve_gcp_project};
use crate::gcp_http::GcpHttpClient;
use crate::runtime::DaemonHandle;

const GATE_EVIDENCE_VALID_S: i64 = 30 * 86_400;
const GCS_PROBE_PREFIX: &str = "ultra-cockpit-gate-probes";
const EXPECTED_MCP_TOOL_COUNT: usize = 7;
const DRAFT_2020_12_SCHEMA: &str = "https://json-schema.org/draft/2020-12/schema";
const DEFAULT_WAVE1_GATES: [&str; 5] = ["G10", "G8", "G5", "G6", "G7"];

pub fn discover_gcs_bucket(project: &str) -> String {
    std::env::var("ULTRA_GATE_GCS_BUCKET")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{project}-batch-processing"))
}

// ---------------------------------------------------------------------------
// Cloud discovery and signing helpers (secrets always wrapped in SecretToken)
// ---------------------------------------------------------------------------

async fn discover_signer_service_account(
    http: &Client,
    bearer: &str,
    project: &str,
) -> Result<String, String> {
    if let Ok(sa) = std::env::var("ULTRA_GATE_SIGNER_SA") {
        let sa = sa.trim();
        if !sa.is_empty() {
            return Ok(sa.to_string());
        }
    }
    let url = format!("https://iam.googleapis.com/v1/projects/{project}/serviceAccounts");
    let resp = http
        .get(&url)
        .header(header::AUTHORIZATION, bearer)
        .header("x-goog-user-project", project)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("IAM list serviceAccounts transport failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!(
            "IAM list serviceAccounts returned HTTP {}",
            status.as_u16()
        ));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("IAM list serviceAccounts JSON parse failed: {e}"))?;
    let accounts = body
        .get("accounts")
        .and_then(Value::as_array)
        .ok_or("IAM response missing accounts array")?;
    let enabled: Vec<&str> = accounts
        .iter()
        .filter(|a| !a.get("disabled").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|a| a.get("email").and_then(Value::as_str))
        .collect();
    let preferred = format!("ultra-cockpit-signer@{project}.iam.gserviceaccount.com");
    if let Some(signer) = enabled.iter().copied().find(|e| *e == preferred) {
        return Ok(signer.to_string());
    }
    if let Some(compute) = enabled
        .iter()
        .copied()
        .find(|e| e.ends_with("-compute@developer.gserviceaccount.com"))
    {
        return Ok(compute.to_string());
    }
    enabled
        .first()
        .copied()
        .map(str::to_string)
        .ok_or_else(|| "no enabled service account found in project".into())
}

#[allow(clippy::too_many_arguments)]
async fn sign_gcs_v4_put_url(
    http: &Client,
    bearer: &str,
    project: &str,
    sa_email: &str,
    bucket: &str,
    object: &str,
    unix_s: i64,
    expires_s: u64,
    content_length: usize,
) -> Result<SecretToken, String> {
    let (date, stamp, canonical_uri, canonical_query, canonical_request) =
        build_gcs_v4_canonical_request(bucket, object, sa_email, unix_s, expires_s, content_length);
    let string_to_sign = build_gcs_v4_string_to_sign(&date, &stamp, &canonical_request);
    let encoded_payload = base64_encode(string_to_sign.as_bytes());
    let sign_url = format!(
        "https://iamcredentials.googleapis.com/v1/projects/-/serviceAccounts/{}:signBlob",
        percent_encode(sa_email)
    );
    let resp = http
        .post(&sign_url)
        .header(header::AUTHORIZATION, bearer)
        .header("x-goog-user-project", project)
        .json(&json!({ "payload": encoded_payload }))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("IAM signBlob transport failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("IAM signBlob returned HTTP {}", status.as_u16()));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("IAM signBlob JSON parse failed: {e}"))?;
    let signed_b64 = body
        .get("signedBlob")
        .and_then(Value::as_str)
        .ok_or("IAM signBlob response missing signedBlob")?;
    let sig_bytes = base64_decode(signed_b64)?;
    let sig_hex = hex_encode(&sig_bytes);
    Ok(SecretToken::new(format!(
        "https://{GCS_HOST}{canonical_uri}?{canonical_query}&X-Goog-Signature={sig_hex}"
    )))
}

async fn gcs_get_object_status_and_hash(
    http: &Client,
    bearer: &str,
    project: &str,
    bucket: &str,
    object: &str,
) -> Result<(StatusCode, Option<String>), String> {
    let url = format!(
        "https://{GCS_HOST}/storage/v1/b/{}/o/{}?alt=media",
        percent_encode(bucket),
        percent_encode(object)
    );
    let resp = http
        .get(&url)
        .header(header::AUTHORIZATION, bearer)
        .header("x-goog-user-project", project)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("GCS GET transport failed: {e}"))?;
    let status = resp.status();
    if status.is_success() {
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("GCS GET body read failed: {e}"))?;
        Ok((status, Some(sha256_hex(&bytes))))
    } else {
        Ok((status, None))
    }
}

async fn gcs_delete_object(
    http: &Client,
    bearer: &str,
    project: &str,
    bucket: &str,
    object: &str,
) -> Result<StatusCode, String> {
    let url = format!(
        "https://{GCS_HOST}/storage/v1/b/{}/o/{}",
        percent_encode(bucket),
        percent_encode(object)
    );
    let resp = http
        .delete(&url)
        .header(header::AUTHORIZATION, bearer)
        .header("x-goog-user-project", project)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("GCS DELETE transport failed: {e}"))?;
    Ok(resp.status())
}

async fn gcs_signed_put(
    http: &Client,
    signed_url: &str,
    body: Vec<u8>,
) -> Result<StatusCode, String> {
    let content_len = body.len();
    let resp = http
        .put(signed_url)
        .header(header::CONTENT_LENGTH, content_len)
        .header("x-goog-if-generation-match", "0")
        .body(body)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|_| "GCS signed PUT transport failed".to_string())?;
    Ok(resp.status())
}

fn gate_fail(
    gate_id: &'static str,
    summary: impl Into<String>,
    detail: impl Into<String>,
) -> LocalProbeResult {
    LocalProbeResult {
        gate_id,
        status: GateStatus::Fail,
        evidence_summary: summary.into(),
        detail: detail.into(),
    }
}

fn gate_pass(
    gate_id: &'static str,
    summary: impl Into<String>,
    detail: impl Into<String>,
) -> LocalProbeResult {
    LocalProbeResult {
        gate_id,
        status: GateStatus::Pass,
        evidence_summary: summary.into(),
        detail: detail.into(),
    }
}

// ---------------------------------------------------------------------------
// Live gate verifiers
// ---------------------------------------------------------------------------

async fn verify_g10() -> LocalProbeResult {
    match tokio::task::spawn_blocking(ultra_gates::probes::probe_g10_sqlite_vec).await {
        Ok(res) => res,
        Err(e) => gate_fail("G10", "G10 worker panicked", e.to_string()),
    }
}

async fn verify_g8(daemon: &DaemonHandle, profile_id: &str, project: &str) -> LocalProbeResult {
    let local = GcpHttpClient::shared().local_client();
    let remote = GcpHttpClient::shared().http_client();

    // 1. Local :4011 health check.
    let health = match local
        .get("http://127.0.0.1:4011/health")
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        Ok(r) => r.status(),
        Err(e) => return gate_fail("G8", "Local :4011 MCP health failed", e.to_string()),
    };
    if health != StatusCode::OK {
        return gate_fail(
            "G8",
            "Local :4011 MCP health non-200",
            format!("HTTP {}", health.as_u16()),
        );
    }

    // 2. Foreign Origin rejection -> HTTP 403.
    let list_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": {}
    });
    let evil_status = match local
        .post("http://127.0.0.1:4011/mcp")
        .header(header::ORIGIN, "https://evil.example")
        .json(&list_req)
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        Ok(r) => r.status(),
        Err(e) => return gate_fail("G8", "Local MCP Origin check failed", e.to_string()),
    };
    if evil_status != StatusCode::FORBIDDEN {
        return gate_fail(
            "G8",
            "Local MCP did not reject foreign Origin",
            format!("Expected HTTP 403, got HTTP {}", evil_status.as_u16()),
        );
    }

    // 3. Exact 7 Draft 2020-12 tools with additionalProperties=false.
    let tools_resp = match local
        .post("http://127.0.0.1:4011/mcp")
        .json(&list_req)
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => v,
            Err(e) => return gate_fail("G8", "Local MCP tools/list JSON invalid", e.to_string()),
        },
        Ok(r) => {
            return gate_fail(
                "G8",
                "Local MCP tools/list failed",
                format!("HTTP {}", r.status().as_u16()),
            );
        }
        Err(e) => return gate_fail("G8", "Local MCP tools/list transport failed", e.to_string()),
    };
    let Some(local_tools) = tools_resp
        .pointer("/result/tools")
        .and_then(Value::as_array)
    else {
        return gate_fail(
            "G8",
            "Local MCP tools/list missing result.tools",
            "invalid response shape",
        );
    };
    if local_tools.len() != EXPECTED_MCP_TOOL_COUNT {
        return gate_fail(
            "G8",
            format!(
                "Local MCP exposed {} tools (expected {EXPECTED_MCP_TOOL_COUNT})",
                local_tools.len()
            ),
            "strict 7-tool boundary violated",
        );
    }
    for tool in local_tools {
        let name = tool.get("name").and_then(Value::as_str).unwrap_or("unknown");
        let schema_ok = tool.pointer("/inputSchema/$schema").and_then(Value::as_str)
            == Some(DRAFT_2020_12_SCHEMA);
        let strict_props = tool
            .pointer("/inputSchema/additionalProperties")
            .and_then(Value::as_bool)
            == Some(false);
        if !schema_ok || !strict_props {
            return gate_fail(
                "G8",
                format!("Local MCP tool {name} failed Draft 2020-12 strict schema check"),
                format!("schema_ok={schema_ok} additionalProperties_false={strict_props}"),
            );
        }
    }

    // 4. All 3 mutating tools must be refused over loopback HTTP.
    for mut_tool in [
        "ultra_lease_request",
        "ultra_lease_stop",
        "ultra_manifest_dispatch",
    ] {
        let call_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": mut_tool, "arguments": {} }
        });
        let resp = match local
            .post("http://127.0.0.1:4011/mcp")
            .json(&call_req)
            .timeout(Duration::from_secs(5))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return gate_fail(
                    "G8",
                    format!("Local MCP refusal probe failed for {mut_tool}"),
                    e.to_string(),
                );
            }
        };
        let status = resp.status();
        let body_text = resp.text().await.unwrap_or_default();
        let body_json = serde_json::from_str::<Value>(&body_text).ok();
        let rpc_err = body_json.as_ref().and_then(|v| v.get("error")).is_some()
            || body_json
                .as_ref()
                .and_then(|v| v.pointer("/result/isError"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let mentions_disabled = body_text.to_ascii_lowercase().contains("disabled");
        if (status.is_success() && !rpc_err) || !mentions_disabled {
            return gate_fail(
                "G8",
                format!("Local MCP did not cleanly disable {mut_tool}"),
                format!(
                    "HTTP {} rpc_err={rpc_err} disabled_msg={mentions_disabled}",
                    status.as_u16()
                ),
            );
        }
    }

    // 5. Colab & Notebook API enablement on GCP project.
    let meta = match GcpHttpClient::shared().collect_service_metadata(project).await {
        Ok(m) => m,
        Err(e) => return gate_fail("G8", "GCP service metadata check failed", e),
    };
    if !(meta.colaboratory_enabled && meta.notebook_enabled) {
        return gate_fail(
            "G8",
            "Colab/Notebook APIs not both enabled",
            format!(
                "colaboratory={} notebook={}",
                meta.colaboratory_enabled, meta.notebook_enabled
            ),
        );
    }

    // 6. Read-only live Colab MCP initialize + tools/list via verified OAuth session.
    let Some(provider) = daemon.provider() else {
        return gate_fail(
            "G8",
            "Provider runtime unavailable for Colab MCP check",
            "disabled",
        );
    };
    let pid = profile_id.to_string();
    let account = match daemon
        .ledger_read(move |w| {
            let accounts = w.list_accounts()?;
            Ok(accounts.into_iter().find(|a| a.profile_id == pid))
        })
        .await
    {
        Ok(Some(a)) => a,
        Ok(None) => return gate_fail("G8", format!("Unknown account {profile_id}"), "no profile"),
        Err(e) => return gate_fail("G8", "Account lookup failed", e.to_string()),
    };
    let expected = account.verified_subject_id.clone();
    let session = match provider.session(&account, expected.as_deref()).await {
        Ok(s) => s,
        Err(e) => {
            return gate_fail(
                "G8",
                "Colab OAuth session failed for MCP check",
                e.to_string(),
            );
        }
    };
    let colab_tools = match colab_mcp_initialize_and_list(remote, &session, project).await {
        Ok(tools) => tools,
        Err(e) => return gate_fail("G8", "Colab MCP check failed", e),
    };
    if colab_tools.is_empty() {
        return gate_fail("G8", "Colab MCP returned 0 tools", "empty tool list");
    }
    for tool in &colab_tools {
        let valid_name = tool
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| !n.is_empty());
        let valid_schema = tool.get("inputSchema").is_some_and(Value::is_object);
        if !valid_name || !valid_schema {
            return gate_fail(
                "G8",
                "Colab MCP tool missing name or object inputSchema",
                "upstream schema mismatch",
            );
        }
    }

    gate_pass(
        "G8",
        format!(
            "Local 7/7 Draft 2020-12 MCP + Origin/mutation locks; Colab MCP {} tools",
            colab_tools.len()
        ),
        format!(
            "Verified :4011 health=200, evil Origin=403, 3/3 mutations disabled, colaboratory+notebook APIs enabled, and live Colab MCP initialize+tools/list ({} tools).",
            colab_tools.len()
        ),
    )
}

async fn verify_g5(daemon: &DaemonHandle, project: &str) -> LocalProbeResult {
    let gcp = GcpHttpClient::shared();
    let http = gcp.http_client();
    let (tok, quota_project) = match gcp.google_access_token(project).await {
        Ok(pair) => pair,
        Err(e) => return gate_fail("G5", "ADC token acquisition failed", e),
    };
    let bearer = format!("Bearer {}", tok.expose());
    let bucket = discover_gcs_bucket(&quota_project);
    let sa_email = match discover_signer_service_account(http, &bearer, &quota_project).await {
        Ok(sa) => sa,
        Err(e) => return gate_fail("G5", "Signer service account discovery failed", e),
    };

    let run_id = Uuid::new_v4().simple().to_string();
    let obj_main = format!("{GCS_PROBE_PREFIX}/g5-{run_id}-main.bin");
    let obj_len = format!("{GCS_PROBE_PREFIX}/g5-{run_id}-len.bin");
    let obj_sig = format!("{GCS_PROBE_PREFIX}/g5-{run_id}-sig.bin");
    let payload = format!("ultra-cockpit-g5-probe-{run_id}\n").into_bytes();
    let expected_hash = sha256_hex(&payload);
    let now = daemon.now().wall_s;

    let result = async {
        let signed_main = sign_gcs_v4_put_url(
            http,
            &bearer,
            &quota_project,
            &sa_email,
            &bucket,
            &obj_main,
            now,
            300,
            payload.len(),
        )
        .await?;

        let put1 = gcs_signed_put(http, signed_main.expose(), payload.clone()).await?;
        if put1 != StatusCode::OK {
            return Err(format!(
                "valid V4 PUT returned HTTP {} (expected 200)",
                put1.as_u16()
            ));
        }
        let (get_status, got_hash) =
            gcs_get_object_status_and_hash(http, &bearer, &quota_project, &bucket, &obj_main)
                .await?;
        if get_status != StatusCode::OK || got_hash.as_deref() != Some(expected_hash.as_str()) {
            return Err(format!(
                "readback hash check failed (HTTP {}, hash_match={})",
                get_status.as_u16(),
                got_hash.as_deref() == Some(expected_hash.as_str())
            ));
        }

        let put_dup = gcs_signed_put(http, signed_main.expose(), payload.clone()).await?;
        if put_dup != StatusCode::PRECONDITION_FAILED {
            return Err(format!(
                "duplicate PUT returned HTTP {} (expected 412)",
                put_dup.as_u16()
            ));
        }

        let signed_len = sign_gcs_v4_put_url(
            http,
            &bearer,
            &quota_project,
            &sa_email,
            &bucket,
            &obj_len,
            now,
            300,
            payload.len(),
        )
        .await?;
        let mut wrong_body = payload.clone();
        wrong_body.extend_from_slice(b"extra");
        let put_len = gcs_signed_put(http, signed_len.expose(), wrong_body).await?;
        if !matches!(put_len, StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN) {
            return Err(format!(
                "wrong-length PUT returned HTTP {} (expected 400 or 403)",
                put_len.as_u16()
            ));
        }

        let signed_sig = sign_gcs_v4_put_url(
            http,
            &bearer,
            &quota_project,
            &sa_email,
            &bucket,
            &obj_sig,
            now,
            300,
            payload.len(),
        )
        .await?;
        let tampered = flip_last_hex_char(signed_sig.expose())?;
        let put_tampered = gcs_signed_put(http, &tampered, payload.clone()).await?;
        if put_tampered != StatusCode::FORBIDDEN {
            return Err(format!(
                "tampered-signature PUT returned HTTP {} (expected 403)",
                put_tampered.as_u16()
            ));
        }

        Ok::<_, String>((put_len.as_u16(), put_tampered.as_u16()))
    }
    .await;

    let del_main = gcs_delete_object(http, &bearer, &quota_project, &bucket, &obj_main).await;
    let _ = gcs_delete_object(http, &bearer, &quota_project, &bucket, &obj_len).await;
    let _ = gcs_delete_object(http, &bearer, &quota_project, &bucket, &obj_sig).await;
    let verify_gone =
        gcs_get_object_status_and_hash(http, &bearer, &quota_project, &bucket, &obj_main).await;

    let (len_code, sig_code) = match result {
        Ok(codes) => codes,
        Err(e) => return gate_fail("G5", "GCS V4 upload lock check failed", e),
    };
    let del_code = match del_main {
        Ok(s) if matches!(s, StatusCode::NO_CONTENT | StatusCode::OK) => s.as_u16(),
        Ok(s) => {
            return gate_fail(
                "G5",
                "GCS probe cleanup DELETE failed",
                format!("HTTP {}", s.as_u16()),
            );
        }
        Err(e) => return gate_fail("G5", "GCS probe cleanup DELETE error", e),
    };
    match verify_gone {
        Ok((StatusCode::NOT_FOUND, _)) => {}
        Ok((s, _)) => {
            return gate_fail(
                "G5",
                "GCS probe object still present after DELETE",
                format!("GET returned HTTP {}", s.as_u16()),
            );
        }
        Err(e) => return gate_fail("G5", "GCS probe 404 confirmation error", e),
    }

    gate_pass(
        "G5",
        format!(
            "GCS V4 PUT locked: 200+SHA256, dup 412, len {len_code}, sig {sig_code}, cleanup {del_code}->404"
        ),
        format!(
            "Tested gs://{bucket}/{GCS_PROBE_PREFIX}/ via IAM signBlob with generation=0 and signed content-length; verified object deletion."
        ),
    )
}

async fn verify_g6(daemon: &DaemonHandle, project: &str) -> LocalProbeResult {
    let gcp = GcpHttpClient::shared();
    let http = gcp.http_client();
    let (tok, quota_project) = match gcp.google_access_token(project).await {
        Ok(pair) => pair,
        Err(e) => return gate_fail("G6", "ADC token acquisition failed", e),
    };
    let bearer = format!("Bearer {}", tok.expose());
    let bucket = discover_gcs_bucket(&quota_project);
    let sa_email = match discover_signer_service_account(http, &bearer, &quota_project).await {
        Ok(sa) => sa,
        Err(e) => return gate_fail("G6", "Signer service account discovery failed", e),
    };

    let run_id = Uuid::new_v4().simple().to_string();
    let obj_short = format!("{GCS_PROBE_PREFIX}/g6-{run_id}-short.bin");
    let obj_long = format!("{GCS_PROBE_PREFIX}/g6-{run_id}-long.bin");
    let payload = format!("ultra-cockpit-g6-probe-{run_id}\n").into_bytes();
    let expected_hash = sha256_hex(&payload);

    let result = async {
        let now_short = daemon.now().wall_s;
        let expired_url = sign_gcs_v4_put_url(
            http,
            &bearer,
            &quota_project,
            &sa_email,
            &bucket,
            &obj_short,
            now_short,
            15,
            payload.len(),
        )
        .await?;
        tracing::info!(
            gate = "G6",
            "waiting 18s for short-lived signBlob URL expiry check"
        );
        tokio::time::sleep(Duration::from_secs(18)).await;
        let exp_status = gcs_signed_put(http, expired_url.expose(), payload.clone()).await?;
        if !matches!(exp_status, StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN) {
            return Err(format!(
                "expired 15s signBlob URL returned HTTP {} (expected 400 or 403)",
                exp_status.as_u16()
            ));
        }

        let now_renew = daemon.now().wall_s;
        let renewed_url = sign_gcs_v4_put_url(
            http,
            &bearer,
            &quota_project,
            &sa_email,
            &bucket,
            &obj_short,
            now_renew,
            300,
            payload.len(),
        )
        .await?;
        let renew_status = gcs_signed_put(http, renewed_url.expose(), payload.clone()).await?;
        if renew_status != StatusCode::OK {
            return Err(format!(
                "renewed signBlob PUT returned HTTP {} (expected 200)",
                renew_status.as_u16()
            ));
        }
        let (gs1, gh1) =
            gcs_get_object_status_and_hash(http, &bearer, &quota_project, &bucket, &obj_short)
                .await?;
        if gs1 != StatusCode::OK || gh1.as_deref() != Some(expected_hash.as_str()) {
            return Err("renewed object readback hash mismatch".into());
        }

        let long_url = sign_gcs_v4_put_url(
            http,
            &bearer,
            &quota_project,
            &sa_email,
            &bucket,
            &obj_long,
            now_renew,
            21_900,
            payload.len(),
        )
        .await?;
        let long_status = gcs_signed_put(http, long_url.expose(), payload.clone()).await?;
        if long_status != StatusCode::OK {
            return Err(format!(
                "6h5m (21900s) signBlob PUT returned HTTP {} (expected 200)",
                long_status.as_u16()
            ));
        }
        let (gs2, gh2) =
            gcs_get_object_status_and_hash(http, &bearer, &quota_project, &bucket, &obj_long)
                .await?;
        if gs2 != StatusCode::OK || gh2.as_deref() != Some(expected_hash.as_str()) {
            return Err("6h5m object readback hash mismatch".into());
        }

        Ok::<_, String>(exp_status.as_u16())
    }
    .await;

    let del1 = gcs_delete_object(http, &bearer, &quota_project, &bucket, &obj_short).await;
    let del2 = gcs_delete_object(http, &bearer, &quota_project, &bucket, &obj_long).await;
    let gone1 =
        gcs_get_object_status_and_hash(http, &bearer, &quota_project, &bucket, &obj_short).await;
    let gone2 =
        gcs_get_object_status_and_hash(http, &bearer, &quota_project, &bucket, &obj_long).await;

    let exp_code = match result {
        Ok(c) => c,
        Err(e) => return gate_fail("G6", "IAM signBlob expiry/renewal check failed", e),
    };
    let clean_ok = matches!(del1, Ok(StatusCode::NO_CONTENT | StatusCode::OK))
        && matches!(del2, Ok(StatusCode::NO_CONTENT | StatusCode::OK))
        && matches!(gone1, Ok((StatusCode::NOT_FOUND, _)))
        && matches!(gone2, Ok((StatusCode::NOT_FOUND, _)));
    if !clean_ok {
        return gate_fail(
            "G6",
            "GCS cleanup incomplete after G6 probe",
            "expected DELETE->404",
        );
    }

    gate_pass(
        "G6",
        format!(
            "signBlob 15s expired ({exp_code}), renewed (200), 6h5m=21900s (200), cleanup->404"
        ),
        format!(
            "Bounded Option 2A proof on gs://{bucket}/{GCS_PROBE_PREFIX}/: verified real expiry refusal after 18s, fresh IAM signBlob renewal, and 21900s TTL issuance."
        ),
    )
}

async fn resolve_gemini_api_key(
    http: &Client,
    bearer: &str,
    project: &str,
) -> Result<SecretToken, String> {
    if let Ok(key) = std::env::var("GEMINI_API_KEY") {
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            return Ok(SecretToken::new(trimmed.to_string()));
        }
    }
    let list_url = format!(
        "https://apikeys.googleapis.com/v2/projects/{project}/locations/global/keys"
    );
    let resp = http
        .get(&list_url)
        .header(header::AUTHORIZATION, bearer)
        .header("x-goog-user-project", project)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("apikeys list transport failed: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("apikeys list returned HTTP {}", status.as_u16()));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("apikeys list JSON parse failed: {e}"))?;
    let keys = body
        .get("keys")
        .and_then(Value::as_array)
        .ok_or("apikeys list missing keys array")?;
    let chosen = keys
        .iter()
        .find(|k| {
            k.get("displayName")
                .and_then(Value::as_str)
                .is_some_and(|n| n.contains("Gemini"))
        })
        .or_else(|| {
            keys.iter().find(|k| {
                k.get("displayName")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.contains("Generative Language"))
            })
        })
        .or_else(|| keys.first())
        .and_then(|k| k.get("name").and_then(Value::as_str))
        .ok_or("no usable API key resource found in project")?;
    let str_url = format!("https://apikeys.googleapis.com/v2/{chosen}/keyString");
    let str_resp = http
        .get(&str_url)
        .header(header::AUTHORIZATION, bearer)
        .header("x-goog-user-project", project)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("apikeys keyString transport failed: {e}"))?;
    let str_status = str_resp.status();
    if !str_status.is_success() {
        return Err(format!(
            "apikeys keyString returned HTTP {}",
            str_status.as_u16()
        ));
    }
    let str_body: Value = str_resp
        .json()
        .await
        .map_err(|e| format!("apikeys keyString JSON parse failed: {e}"))?;
    let key_str = str_body
        .get("keyString")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("apikeys keyString response missing keyString")?;
    Ok(SecretToken::new(key_str.to_string()))
}

async fn verify_g7(daemon: &DaemonHandle, project: &str) -> LocalProbeResult {
    let gcp = GcpHttpClient::shared();
    let http = gcp.http_client();
    let local = gcp.local_client();

    match local
        .get("http://127.0.0.1:4010/health")
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        Ok(r) if r.status() == StatusCode::OK => {}
        Ok(r) => {
            return gate_fail(
                "G7",
                "Local :4010 Live surface health non-200",
                format!("HTTP {}", r.status().as_u16()),
            );
        }
        Err(e) => return gate_fail("G7", "Local :4010 Live surface health failed", e.to_string()),
    }

    let (tok, quota_project) = match gcp.google_access_token(project).await {
        Ok(pair) => pair,
        Err(e) => return gate_fail("G7", "ADC token acquisition failed", e),
    };
    let bearer = format!("Bearer {}", tok.expose());
    let api_key = match resolve_gemini_api_key(http, &bearer, &quota_project).await {
        Ok(k) => k,
        Err(e) => return gate_fail("G7", "Gemini API key lookup failed", e),
    };

    let (api_ver, live_model) =
        match gemini_verify_live_ephemeral_token(http, api_key.expose(), daemon.now().wall_s).await
        {
            Ok(pair) => pair,
            Err(e) => return gate_fail("G7", "Gemini Live ephemeral token proof failed", e),
        };

    gate_pass(
        "G7",
        format!(
            "{api_ver}/auth_tokens ({live_model}): 1st use OK, replay rejected, 15s expiry rejected"
        ),
        "Bounded Option 2A proof: verified local :4010 health=200, real Google ephemeral token mint (uses=1), Live WS setupComplete, replay rejection, and expiry rejection.",
    )
}

// ---------------------------------------------------------------------------
// Recording helpers and entry point
// ---------------------------------------------------------------------------

async fn verified_subject_for(
    daemon: &DaemonHandle,
    profile_id: &str,
) -> Result<Option<String>, String> {
    let pid = profile_id.to_string();
    daemon
        .ledger_read(move |w| {
            let accounts = w.list_accounts()?;
            Ok(accounts
                .into_iter()
                .find(|a| a.profile_id == pid)
                .and_then(|a| a.verified_subject_id))
        })
        .await
        .map_err(|e| e.to_string())
}

pub async fn mirror_local_gate_v6(
    daemon: &DaemonHandle,
    profile_id: &str,
    gate_id: &str,
    status: GateStatus,
    summary: &str,
    detail: &str,
) {
    let Ok(Some(subject)) = verified_subject_for(daemon, profile_id).await else {
        return;
    };
    let now = daemon.now().wall_s;
    let hash = evidence_hash(&[
        profile_id,
        &subject,
        gate_id,
        status.as_str(),
        summary,
        detail,
        &now.to_string(),
    ]);
    let (pid, gid, sum, det) = (
        profile_id.to_string(),
        gate_id.to_string(),
        summary.to_string(),
        detail.to_string(),
    );
    let _ = daemon
        .ledger(move |w| {
            w.record_gate_evidence_v6(&GateEvidenceRecord {
                profile_id: &pid,
                gate_id: &gid,
                status,
                tail_s_unlocked: None,
                evidence_summary: &sum,
                detail: &det,
                verified_wall_s: now,
                verified_subject_id: &subject,
                hardware_key: None,
                image_version: None,
                policy_rev: GATE_POLICY_REV,
                expires_wall_s: Some(now.saturating_add(GATE_EVIDENCE_VALID_S)),
                evidence_hash: &hash,
                source: TrustedGateSource::DaemonInternal,
            })
        })
        .await;
}

/// Run the requested Wave 1 automated gate verifiers and record trusted v6 evidence.
pub async fn run_verifiers(
    daemon: &DaemonHandle,
    profile_id: &str,
    requested_gates: &[String],
) -> Result<(), String> {
    let cfg = CollectorConfig::from_env();
    if cfg.disabled {
        return Err("collectors are disabled; refusing to run external gate verifiers".into());
    }
    let gates: Vec<String> = if requested_gates.is_empty() {
        DEFAULT_WAVE1_GATES
            .iter()
            .map(|g| (*g).to_string())
            .collect()
    } else {
        requested_gates
            .iter()
            .map(|g| g.trim().to_ascii_uppercase())
            .collect()
    };
    for gid in &gates {
        if !DEFAULT_WAVE1_GATES.contains(&gid.as_str()) {
            return Err(format!(
                "unsupported Wave 1 gate verifier '{gid}' (supported: G10, G8, G5, G6, G7)"
            ));
        }
    }
    let subject = verified_subject_for(daemon, profile_id)
        .await?
        .ok_or_else(|| format!("account '{profile_id}' has no verified Google subject ID yet"))?;
    let project = resolve_gcp_project(&cfg).await;

    for gid in gates {
        let res = match gid.as_str() {
            "G10" => verify_g10().await,
            "G8" => verify_g8(daemon, profile_id, &project).await,
            "G5" => verify_g5(daemon, &project).await,
            "G6" => verify_g6(daemon, &project).await,
            "G7" => verify_g7(daemon, &project).await,
            _ => continue,
        };
        let now = daemon.now().wall_s;
        let hash = evidence_hash(&[
            profile_id,
            &subject,
            res.gate_id,
            res.status.as_str(),
            &res.evidence_summary,
            &res.detail,
            &now.to_string(),
        ]);
        let (pid, gate_id_s, sum, det, subj) = (
            profile_id.to_string(),
            res.gate_id.to_string(),
            res.evidence_summary.clone(),
            res.detail.clone(),
            subject.clone(),
        );
        daemon
            .ledger(move |w| {
                w.record_gate_evidence_v6(&GateEvidenceRecord {
                    profile_id: &pid,
                    gate_id: &gate_id_s,
                    status: res.status,
                    tail_s_unlocked: None,
                    evidence_summary: &sum,
                    detail: &det,
                    verified_wall_s: now,
                    verified_subject_id: &subj,
                    hardware_key: None,
                    image_version: None,
                    policy_rev: GATE_POLICY_REV,
                    expires_wall_s: Some(now.saturating_add(GATE_EVIDENCE_VALID_S)),
                    evidence_hash: &hash,
                    source: TrustedGateSource::DaemonInternal,
                })
            })
            .await
            .map_err(|e| e.to_string())?;
        let _ = daemon
            .record_gate_internal(res.gate_id, res.status, res.evidence_summary, res.detail)
            .await;
    }
    Ok(())
}
