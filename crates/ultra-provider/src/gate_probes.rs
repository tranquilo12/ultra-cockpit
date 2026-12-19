//! Pure encoding, GCS V4 signing, MCP response parsing, and Gemini Live WS helpers
//! used by daemon safety-gate verifiers (`G5`, `G6`, `G7`, `G8`).
//!
//! Lives in `ultra-provider` because this crate already depends on `futures-util`, `hex`,
//! `sha2`, and `tokio-tungstenite`, keeping `Cargo.lock` and manifests unchanged.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::secret::SecretToken;

pub const GCS_HOST: &str = "storage.googleapis.com";
pub const GCS_SIGNED_HEADERS: &str = "content-length;host;x-goog-if-generation-match";

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard RFC 4648 base64 encoding with `=` padding.
pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(B64_TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn b64_val(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Standard RFC 4648 base64 decoding (ignores ASCII whitespace).
pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        return Err("invalid base64 length".into());
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let last_idx = bytes.len() / 4 - 1;
    for (idx, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let p2 = chunk[2] == b'=';
        let p3 = chunk[3] == b'=';
        if (p2 || p3) && idx != last_idx {
            return Err("unexpected base64 padding".into());
        }
        if p2 && !p3 {
            return Err("invalid base64 padding".into());
        }
        let v0 = u32::from(b64_val(chunk[0]).ok_or("invalid base64 character")?);
        let v1 = u32::from(b64_val(chunk[1]).ok_or("invalid base64 character")?);
        let v2 = if p2 {
            0
        } else {
            u32::from(b64_val(chunk[2]).ok_or("invalid base64 character")?)
        };
        let v3 = if p3 {
            0
        } else {
            u32::from(b64_val(chunk[3]).ok_or("invalid base64 character")?)
        };
        let triple = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
        out.push(((triple >> 16) & 0xff) as u8);
        if !p2 {
            out.push(((triple >> 8) & 0xff) as u8);
        }
        if !p3 {
            out.push((triple & 0xff) as u8);
        }
    }
    Ok(out)
}

/// Lowercase hexadecimal encoding.
pub fn hex_encode(bytes: &[u8]) -> String {
    hex::encode(bytes)
}

/// Lowercase hexadecimal SHA-256 digest.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// RFC 3986 percent-encoding (unreserved: `A-Za-z0-9-_.~`).
pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            let hex = b"0123456789ABCDEF";
            out.push(hex[(byte >> 4) as usize] as char);
            out.push(hex[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

/// Format Unix seconds as RFC 3339 UTC (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn format_rfc3339(unix_s: i64) -> String {
    crate::rfc3339::format(unix_s)
}

/// Format Unix seconds as Google V4 `(YYYYMMDD, YYYYMMDDTHHMMSSZ)`.
pub fn format_goog_date_and_stamp(unix_s: i64) -> (String, String) {
    let rfc = crate::rfc3339::format(unix_s);
    // `YYYY-MM-DDTHH:MM:SSZ` -> strip `-` and `:`.
    let date = format!("{}{}{}", &rfc[0..4], &rfc[5..7], &rfc[8..10]);
    let stamp = format!("{date}T{}{}{}Z", &rfc[11..13], &rfc[14..16], &rfc[17..19]);
    (date, stamp)
}

/// Build `(date, stamp, canonical_uri, canonical_query, canonical_request)` for a GCS V4 signed
/// PUT locking `content-length`, `host`, and `x-goog-if-generation-match:0`.
pub fn build_gcs_v4_canonical_request(
    bucket: &str,
    object: &str,
    sa_email: &str,
    unix_s: i64,
    expires_s: u64,
    content_length: usize,
) -> (String, String, String, String, String) {
    let (date, stamp) = format_goog_date_and_stamp(unix_s);
    let encoded_obj = object
        .split('/')
        .map(percent_encode)
        .collect::<Vec<_>>()
        .join("/");
    let canonical_uri = format!("/{}/{encoded_obj}", percent_encode(bucket));
    let credential = format!("{sa_email}/{date}/auto/storage/goog4_request");
    let canonical_query = format!(
        "X-Goog-Algorithm=GOOG4-RSA-SHA256&X-Goog-Credential={}&X-Goog-Date={stamp}&X-Goog-Expires={expires_s}&X-Goog-SignedHeaders={}",
        percent_encode(&credential),
        percent_encode(GCS_SIGNED_HEADERS)
    );
    let canonical_headers =
        format!("content-length:{content_length}\nhost:{GCS_HOST}\nx-goog-if-generation-match:0\n");
    let canonical_request = format!(
        "PUT\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{GCS_SIGNED_HEADERS}\nUNSIGNED-PAYLOAD"
    );
    (date, stamp, canonical_uri, canonical_query, canonical_request)
}

/// Build the `GOOG4-RSA-SHA256` string-to-sign from a canonical request.
pub fn build_gcs_v4_string_to_sign(
    date: &str,
    stamp: &str,
    canonical_request: &str,
) -> String {
    let digest = sha256_hex(canonical_request.as_bytes());
    format!("GOOG4-RSA-SHA256\n{stamp}\n{date}/auto/storage/goog4_request\n{digest}")
}

/// Assemble the final signed URL (wrapped in `SecretToken` so `Debug` redacts it).
pub fn assemble_gcs_v4_signed_url(
    canonical_uri: &str,
    canonical_query: &str,
    signature_hex: &str,
) -> SecretToken {
    SecretToken::new(format!(
        "https://{GCS_HOST}{canonical_uri}?{canonical_query}&X-Goog-Signature={signature_hex}"
    ))
}

/// Flip the last hex digit of a signed URL's `X-Goog-Signature` for tamper testing.
pub fn flip_last_hex_char(url: &str) -> Result<String, String> {
    let mut chars: Vec<char> = url.chars().collect();
    let last = chars.last_mut().ok_or("empty signed URL")?;
    *last = match *last {
        '0' => '1',
        '1'..='9' => '0',
        'a' => 'b',
        'b'..='f' => 'a',
        'A' => 'B',
        'B'..='F' => 'A',
        _ => return Err("signed URL does not end with a hex signature".into()),
    };
    Ok(chars.into_iter().collect())
}

/// Parse JSON or SSE (`data: {...}`) payload from a Google MCP HTTP response.
pub fn parse_mcp_response_json(body: &str) -> Result<Value, String> {
    let trimmed = body.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Ok(v);
    }
    let mut last_json = None;
    for line in trimmed.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("data:") {
            let data = rest.trim();
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(data) {
                last_json = Some(v);
            }
        }
    }
    last_json.ok_or_else(|| "MCP response contained neither JSON nor SSE JSON data".into())
}

/// Attempt a Gemini Live `BidiGenerateContentConstrained` WebSocket session with an ephemeral
/// token. Returns `Ok(true)` if `setupComplete` was received, `Ok(false)` if rejected/closed/timed
/// out. Never includes the URL or token in errors or logs.
pub async fn try_gemini_live_constrained(
    api_ver: &str,
    token: &SecretToken,
    live_model: &str,
    wait_s: u64,
) -> Result<bool, String> {
    let url = format!(
        "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.{api_ver}.GenerativeService.BidiGenerateContentConstrained?access_token={}",
        percent_encode(token.expose())
    );
    let conn = tokio::time::timeout(
        Duration::from_secs(wait_s),
        tokio_tungstenite::connect_async(&url),
    )
    .await;
    let (mut ws, _) = match conn {
        Ok(Ok(pair)) => pair,
        Ok(Err(_)) | Err(_) => return Ok(false),
    };
    let setup = json!({ "setup": { "model": live_model } }).to_string();
    if ws.send(WsMessage::Text(setup.into())).await.is_err() {
        return Ok(false);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(wait_s);
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, ws.next()).await {
            Ok(Some(Ok(WsMessage::Text(text)))) => {
                if text.contains("setupComplete") {
                    let _ = ws.close(None).await;
                    return Ok(true);
                }
                if text.contains("error") {
                    let _ = ws.close(None).await;
                    return Ok(false);
                }
            }
            Ok(Some(Ok(WsMessage::Binary(bin)))) => {
                let s = String::from_utf8_lossy(&bin);
                if s.contains("setupComplete") {
                    let _ = ws.close(None).await;
                    return Ok(true);
                }
                if s.contains("error") {
                    let _ = ws.close(None).await;
                    return Ok(false);
                }
            }
            Ok(Some(Ok(WsMessage::Ping(p)))) => {
                let _ = ws.send(WsMessage::Pong(p)).await;
            }
            Ok(Some(Ok(WsMessage::Close(_)))) | Ok(None) | Ok(Some(Err(_))) | Err(_) => {
                return Ok(false);
            }
            Ok(Some(Ok(_))) => {}
        }
    }
    let _ = ws.close(None).await;
    Ok(false)
}

/// Strictly read-only live Colab MCP `initialize` + `tools/list` using a `VerifiedSession`
/// so the OAuth access token never leaves `ultra-provider`.
pub async fn colab_mcp_initialize_and_list(
    http: &reqwest::Client,
    session: &crate::auth::VerifiedSession,
    project: &str,
) -> Result<Vec<Value>, String> {
    let bearer = format!("Bearer {}", session.access_token().expose());
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "ultra-cockpit-gate-g8", "version": "0.1.0" }
        }
    });
    let init_resp = http
        .post("https://colaboratory.googleapis.com/mcp")
        .header(reqwest::header::AUTHORIZATION, &bearer)
        .header(reqwest::header::ACCEPT, "application/json, text/event-stream")
        .header("x-goog-user-project", project)
        .json(&init_req)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("Colab MCP initialize transport failed: {e}"))?;
    let init_status = init_resp.status();
    let session_id = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|h| h.to_str().ok())
        .map(str::to_string);
    if !init_status.is_success() {
        return Err(format!(
            "Colab MCP initialize rejected: HTTP {}",
            init_status.as_u16()
        ));
    }
    let init_body = init_resp.text().await.unwrap_or_default();
    parse_mcp_response_json(&init_body)?;

    let list_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    });
    let mut list_builder = http
        .post("https://colaboratory.googleapis.com/mcp")
        .header(reqwest::header::AUTHORIZATION, &bearer)
        .header(reqwest::header::ACCEPT, "application/json, text/event-stream")
        .header("x-goog-user-project", project)
        .json(&list_req)
        .timeout(Duration::from_secs(15));
    if let Some(ref sid) = session_id {
        list_builder = list_builder.header("Mcp-Session-Id", sid);
    }
    let list_resp = list_builder
        .send()
        .await
        .map_err(|e| format!("Colab MCP tools/list transport failed: {e}"))?;
    let list_status = list_resp.status();
    if !list_status.is_success() {
        return Err(format!(
            "Colab MCP tools/list rejected: HTTP {}",
            list_status.as_u16()
        ));
    }
    let list_body = list_resp.text().await.unwrap_or_default();
    let parsed_list = parse_mcp_response_json(&list_body)?;
    parsed_list
        .pointer("/result/tools")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| "Colab MCP tools/list missing result.tools".into())
}

async fn discover_live_bidi_model_inner(
    http: &reqwest::Client,
    api_key: &SecretToken,
) -> Result<String, String> {
    let resp = http
        .get("https://generativelanguage.googleapis.com/v1beta/models?pageSize=200")
        .header("x-goog-api-key", api_key.expose())
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|_| "models list transport failed".to_string())?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("models list returned HTTP {}", status.as_u16()));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|_| "models list JSON parse failed".to_string())?;
    let models = body
        .get("models")
        .and_then(Value::as_array)
        .ok_or("models list missing models array")?;
    let candidates: Vec<&str> = models
        .iter()
        .filter(|m| {
            m.get("supportedGenerationMethods")
                .and_then(Value::as_array)
                .is_some_and(|methods| {
                    methods
                        .iter()
                        .any(|v| v.as_str() == Some("bidiGenerateContent"))
                })
        })
        .filter_map(|m| m.get("name").and_then(Value::as_str))
        .collect();
    candidates
        .iter()
        .copied()
        .find(|n| n.contains("native-audio"))
        .or_else(|| candidates.iter().copied().find(|n| n.contains("flash")))
        .or_else(|| candidates.first().copied())
        .map(str::to_string)
        .ok_or_else(|| "no model supporting bidiGenerateContent found".into())
}

async fn mint_ephemeral_token_inner(
    http: &reqwest::Client,
    api_key: &SecretToken,
    now_wall_s: i64,
    expire_delta_s: i64,
    new_session_delta_s: i64,
) -> Result<(&'static str, SecretToken), String> {
    let payload = json!({
        "uses": 1,
        "expireTime": format_rfc3339(now_wall_s + expire_delta_s),
        "newSessionExpireTime": format_rfc3339(now_wall_s + new_session_delta_s),
    });
    for ver in ["v1alpha", "v1beta"] {
        let url = format!("https://generativelanguage.googleapis.com/{ver}/auth_tokens");
        let resp = http
            .post(&url)
            .header("x-goog-api-key", api_key.expose())
            .json(&payload)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|_| format!("{ver}/auth_tokens transport failed"))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND && ver == "v1alpha" {
            continue;
        }
        if !status.is_success() {
            return Err(format!(
                "{ver}/auth_tokens returned HTTP {}",
                status.as_u16()
            ));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|_| format!("{ver}/auth_tokens JSON parse failed"))?;
        let name = body
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{ver}/auth_tokens response missing name"))?;
        return Ok((ver, SecretToken::new(name.to_string())));
    }
    Err("auth_tokens endpoint unavailable on v1alpha and v1beta".into())
}

/// Bounded Option 2A Gemini Live ephemeral token proof keeping the API key and minted tokens
/// strictly sealed inside `ultra-provider`. Returns `(api_ver, live_model)`.
pub async fn gemini_verify_live_ephemeral_token(
    http: &reqwest::Client,
    raw_api_key: &str,
    now_wall_s: i64,
) -> Result<(String, String), String> {
    let api_key = SecretToken::new(raw_api_key.to_string());
    let live_model = discover_live_bidi_model_inner(http, &api_key).await?;
    let (api_ver, tok1) = mint_ephemeral_token_inner(http, &api_key, now_wall_s, 90, 60).await?;
    if !try_gemini_live_constrained(api_ver, &tok1, &live_model, 15).await? {
        return Err(format!(
            "First Live WS use rejected ({api_ver}, {live_model}): did not receive setupComplete"
        ));
    }
    if try_gemini_live_constrained(api_ver, &tok1, &live_model, 10).await? {
        return Err("Single-use auth_token accepted a second WS session".into());
    }
    let (api_ver2, tok2) = mint_ephemeral_token_inner(http, &api_key, now_wall_s, 15, 10).await?;
    tracing::info!(
        gate = "G7",
        "waiting 18s for ephemeral auth_token expiry check"
    );
    tokio::time::sleep(Duration::from_secs(18)).await;
    if try_gemini_live_constrained(api_ver2, &tok2, &live_model, 10).await? {
        return Err("Expired auth_token accepted a WS session".into());
    }
    Ok((api_ver.to_string(), live_model))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips_rfc4648_vectors() {
        let vectors = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (plain, encoded) in vectors {
            assert_eq!(base64_encode(plain.as_bytes()), encoded);
            assert_eq!(base64_decode(encoded).unwrap(), plain.as_bytes());
        }
        assert!(base64_decode("abc").is_err());
        assert!(base64_decode("ab=c").is_err());
    }

    #[test]
    fn formats_utc_timestamps_and_percent_encodes() {
        assert_eq!(format_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_rfc3339(1_797_655_392), "2026-12-19T04:43:12Z");
        assert_eq!(
            format_goog_date_and_stamp(1_797_655_392),
            ("20261219".into(), "20261219T044312Z".into())
        );
        assert_eq!(percent_encode("a/b@c:d_e-f.g~h"), "a%2Fb%40c%3Ad_e-f.g~h");
    }

    #[test]
    fn builds_gcs_v4_canonical_request_string_to_sign_and_url() {
        let (date, stamp, uri, query, canonical) = build_gcs_v4_canonical_request(
            "my-bucket",
            "ultra-cockpit-gate-probes/g5-test.bin",
            "sa@my-proj.iam.gserviceaccount.com",
            1_797_655_392,
            300,
            24,
        );
        assert_eq!(date, "20261219");
        assert_eq!(stamp, "20261219T044312Z");
        assert_eq!(uri, "/my-bucket/ultra-cockpit-gate-probes/g5-test.bin");
        assert!(query.starts_with("X-Goog-Algorithm=GOOG4-RSA-SHA256&X-Goog-Credential="));
        assert!(query.contains(
            "sa%40my-proj.iam.gserviceaccount.com%2F20261219%2Fauto%2Fstorage%2Fgoog4_request"
        ));
        assert!(
            query.ends_with("X-Goog-SignedHeaders=content-length%3Bhost%3Bx-goog-if-generation-match")
        );
        assert_eq!(
            canonical,
            format!(
                "PUT\n{uri}\n{query}\ncontent-length:24\nhost:storage.googleapis.com\nx-goog-if-generation-match:0\n\ncontent-length;host;x-goog-if-generation-match\nUNSIGNED-PAYLOAD"
            )
        );

        let sts = build_gcs_v4_string_to_sign(&date, &stamp, &canonical);
        let expected_hash = sha256_hex(canonical.as_bytes());
        assert_eq!(
            sts,
            format!(
                "GOOG4-RSA-SHA256\n20261219T044312Z\n20261219/auto/storage/goog4_request\n{expected_hash}"
            )
        );

        let url = assemble_gcs_v4_signed_url(&uri, &query, "abcdef01");
        assert!(url.expose().starts_with(
            "https://storage.googleapis.com/my-bucket/ultra-cockpit-gate-probes/g5-test.bin?"
        ));
        assert!(url.expose().ends_with("&X-Goog-Signature=abcdef01"));
        assert!(flip_last_hex_char(url.expose()).unwrap().ends_with("00"));
    }

    #[test]
    fn parses_mcp_json_and_sse_payloads() {
        let direct = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"a"}]}}"#;
        assert_eq!(
            parse_mcp_response_json(direct)
                .unwrap()
                .pointer("/result/tools/0/name"),
            Some(&json!("a"))
        );
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"tools\":[{\"name\":\"b\"}]}}\n\n";
        assert_eq!(
            parse_mcp_response_json(sse)
                .unwrap()
                .pointer("/result/tools/0/name"),
            Some(&json!("b"))
        );
        assert!(parse_mcp_response_json("not json or sse").is_err());
    }
}
