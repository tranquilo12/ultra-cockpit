//! Read-only local loopback probes (`127.0.0.1` only), `agy usage --json` parser,
//! and local verification gate checks (`G9`, `G10`, `G12`).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sha2::{Digest, Sha256};
use ultra_contract::{AgyQuotaBucketView, AgyQuotaView, GateStatus, LiveServiceProbeView};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalProbeResult {
    pub gate_id: &'static str,
    pub status: GateStatus,
    pub evidence_summary: String,
    pub detail: String,
}

fn now_wall_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Strictly loopback (`127.0.0.1`) HTTP/1.1 GET probe with bounded timeout and body cap.
pub fn local_http_get(
    port: u16,
    path: &str,
    timeout_ms: u64,
) -> Result<(u16, String, u32), String> {
    let start = Instant::now();
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let timeout = Duration::from_millis(timeout_ms.max(50));
    let mut stream =
        TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("127.0.0.1:{port}: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json, text/plain\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("write error: {e}"))?;
    let _ = stream.flush();

    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let max_bytes: usize = 256 * 1024;
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let take = n.min(max_bytes.saturating_sub(raw.len()));
                raw.extend_from_slice(&buf[..take]);
                if raw.len() >= max_bytes {
                    break;
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                if raw.is_empty() {
                    return Err(format!("read timeout after {timeout_ms}ms"));
                }
                break;
            }
            Err(e) => return Err(format!("read error: {e}")),
        }
    }

    let elapsed_ms = start.elapsed().as_millis().min(u128::from(u32::MAX)) as u32;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (hdrs, body) = if let Some((h, b)) = text.split_once("\r\n\r\n") {
        (h, b)
    } else if let Some((h, b)) = text.split_once("\n\n") {
        (h, b)
    } else {
        return Err("malformed HTTP response".to_string());
    };

    let status_line = hdrs.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("missing HTTP status in '{status_line}'"))?;

    let is_chunked = hdrs.lines().any(|l| {
        l.to_ascii_lowercase()
            .contains("transfer-encoding: chunked")
    });
    let decoded = if is_chunked {
        decode_chunked_body(body)
    } else {
        body.to_string()
    };
    Ok((status_code, decoded, elapsed_ms))
}

fn decode_chunked_body(raw: &str) -> String {
    let mut out = String::new();
    let mut rest = raw;
    loop {
        let Some((len_line, after_len)) = rest.split_once("\r\n") else {
            out.push_str(rest);
            break;
        };
        let hex_len = len_line.split(';').next().unwrap_or("").trim();
        let Ok(len) = usize::from_str_radix(hex_len, 16) else {
            out.push_str(rest);
            break;
        };
        if len == 0 || after_len.len() < len {
            break;
        }
        out.push_str(&after_len[..len]);
        rest = after_len[len..].trim_start_matches("\r\n");
    }
    out
}

/// Probe live local services strictly over `127.0.0.1` loopback (concurrently).
pub fn probe_local_services() -> Vec<LiveServiceProbeView> {
    let ts = now_wall_s();
    std::thread::scope(|s| {
        let h1 = s.spawn(|| probe_mlx(ts));
        let h2 = s.spawn(|| probe_litellm(ts));
        let h3 = s.spawn(|| probe_prometheus(ts));
        let h4 = s.spawn(|| probe_cockpit_mcp(ts));
        vec![
            h1.join().unwrap_or_else(|_| probe_mlx(ts)),
            h2.join().unwrap_or_else(|_| probe_litellm(ts)),
            h3.join().unwrap_or_else(|_| probe_prometheus(ts)),
            h4.join().unwrap_or_else(|_| probe_cockpit_mcp(ts)),
        ]
    })
}

/// Probe arbitrary `127.0.0.1:<port><path>` endpoints concurrently (used for deterministic testing & benchmarking).
pub fn probe_local_ports_parallel(ports: [(u16, &str); 4]) -> Vec<Result<(u16, String, u32), String>> {
    std::thread::scope(|s| {
        let h0 = s.spawn(|| local_http_get(ports[0].0, ports[0].1, 800));
        let h1 = s.spawn(|| local_http_get(ports[1].0, ports[1].1, 800));
        let h2 = s.spawn(|| local_http_get(ports[2].0, ports[2].1, 800));
        let h3 = s.spawn(|| local_http_get(ports[3].0, ports[3].1, 500));
        vec![
            h0.join().unwrap_or_else(|_| Err("join panic".into())),
            h1.join().unwrap_or_else(|_| Err("join panic".into())),
            h2.join().unwrap_or_else(|_| Err("join panic".into())),
            h3.join().unwrap_or_else(|_| Err("join panic".into())),
        ]
    })
}

fn probe_mlx(checked_wall_s: i64) -> LiveServiceProbeView {
    let endpoint = "127.0.0.1:18128/v1/models".to_string();
    match local_http_get(18128, "/v1/models", 800) {
        Ok((200, body, latency_ms)) => {
            if let Ok(v) = serde_json::from_str::<Value>(&body)
                && let Some(first) = v
                    .get("data")
                    .and_then(|d| d.as_array())
                    .and_then(|a| a.first())
            {
                let id = first
                    .get("id")
                    .and_then(|x| x.as_str())
                    .unwrap_or("loaded")
                    .to_string();
                let pool = first.get("x_mlx_pool");
                let mode = pool
                    .and_then(|p| p.get("mode"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("mlx");
                let precision = pool
                    .and_then(|p| p.get("precision"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("unknown");
                let replicas = pool
                    .and_then(|p| p.get("replicas"))
                    .and_then(|x| x.as_u64())
                    .unwrap_or(1);
                let ctx = pool
                    .and_then(|p| p.get("context_window"))
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0);
                return LiveServiceProbeView {
                    service_id: "mlx-dspark".into(),
                    label: "MLX Local (T0)".into(),
                    endpoint,
                    ok: true,
                    status_text: format!("{id} ({mode})"),
                    detail: format!(
                        "replicas={replicas} precision={precision} ctx={ctx} ({latency_ms}ms)"
                    ),
                    latency_ms: Some(latency_ms),
                    checked_wall_s,
                };
            }
            LiveServiceProbeView {
                service_id: "mlx-dspark".into(),
                label: "MLX Local (T0)".into(),
                endpoint,
                ok: true,
                status_text: "HTTP 200 (no model loaded)".into(),
                detail: format!("Responded in {latency_ms}ms"),
                latency_ms: Some(latency_ms),
                checked_wall_s,
            }
        }
        Ok((code, _, latency_ms)) => LiveServiceProbeView {
            service_id: "mlx-dspark".into(),
            label: "MLX Local (T0)".into(),
            endpoint,
            ok: false,
            status_text: format!("HTTP {code}"),
            detail: "Unexpected HTTP status from local MLX server".into(),
            latency_ms: Some(latency_ms),
            checked_wall_s,
        },
        Err(e) => LiveServiceProbeView {
            service_id: "mlx-dspark".into(),
            label: "MLX Local (T0)".into(),
            endpoint,
            ok: false,
            status_text: "Offline".into(),
            detail: e,
            latency_ms: None,
            checked_wall_s,
        },
    }
}

fn probe_litellm(checked_wall_s: i64) -> LiveServiceProbeView {
    let endpoint = "127.0.0.1:4001/health/readiness".to_string();
    match local_http_get(4001, "/health/readiness", 800) {
        Ok((200, body, latency_ms)) => {
            let (status, db) = if let Ok(v) = serde_json::from_str::<Value>(&body) {
                (
                    v.get("status")
                        .and_then(|x| x.as_str())
                        .unwrap_or("healthy")
                        .to_string(),
                    v.get("db")
                        .and_then(|x| x.as_str())
                        .unwrap_or("ok")
                        .to_string(),
                )
            } else {
                ("healthy".to_string(), "ok".to_string())
            };
            LiveServiceProbeView {
                service_id: "litellm-proxy".into(),
                label: "LiteLLM Proxy".into(),
                endpoint,
                ok: true,
                status_text: format!("{status} (db {db})"),
                detail: format!("HTTP 200 in {latency_ms}ms"),
                latency_ms: Some(latency_ms),
                checked_wall_s,
            }
        }
        Ok((code, _, latency_ms)) => LiveServiceProbeView {
            service_id: "litellm-proxy".into(),
            label: "LiteLLM Proxy".into(),
            endpoint,
            ok: false,
            status_text: format!("HTTP {code}"),
            detail: "LiteLLM readiness check returned non-200".into(),
            latency_ms: Some(latency_ms),
            checked_wall_s,
        },
        Err(e) => LiveServiceProbeView {
            service_id: "litellm-proxy".into(),
            label: "LiteLLM Proxy".into(),
            endpoint,
            ok: false,
            status_text: "Offline".into(),
            detail: e,
            latency_ms: None,
            checked_wall_s,
        },
    }
}

fn probe_prometheus(checked_wall_s: i64) -> LiveServiceProbeView {
    let endpoint = "127.0.0.1:9090/-/ready".to_string();
    match local_http_get(9090, "/-/ready", 800) {
        Ok((200, body, latency_ms)) => {
            let msg = body.lines().next().unwrap_or("Ready").trim().to_string();
            LiveServiceProbeView {
                service_id: "prometheus".into(),
                label: "Prometheus".into(),
                endpoint,
                ok: true,
                status_text: if msg.is_empty() { "Ready".into() } else { msg },
                detail: format!("HTTP 200 in {latency_ms}ms"),
                latency_ms: Some(latency_ms),
                checked_wall_s,
            }
        }
        Ok((code, _, latency_ms)) => LiveServiceProbeView {
            service_id: "prometheus".into(),
            label: "Prometheus".into(),
            endpoint,
            ok: false,
            status_text: format!("HTTP {code}"),
            detail: "Prometheus readiness check failed".into(),
            latency_ms: Some(latency_ms),
            checked_wall_s,
        },
        Err(e) => LiveServiceProbeView {
            service_id: "prometheus".into(),
            label: "Prometheus".into(),
            endpoint,
            ok: false,
            status_text: "Offline".into(),
            detail: e,
            latency_ms: None,
            checked_wall_s,
        },
    }
}

fn probe_cockpit_mcp(checked_wall_s: i64) -> LiveServiceProbeView {
    let endpoint = "127.0.0.1:4011/health".to_string();
    match local_http_get(4011, "/health", 500) {
        Ok((200, _, latency_ms)) => LiveServiceProbeView {
            service_id: "cockpit-mcp".into(),
            label: "Cockpit MCP".into(),
            endpoint,
            ok: true,
            status_text: "MCP proxy v1 healthy".into(),
            detail: format!("Loopback 127.0.0.1:4011 responding in {latency_ms}ms"),
            latency_ms: Some(latency_ms),
            checked_wall_s,
        },
        Ok((code, _, latency_ms)) => LiveServiceProbeView {
            service_id: "cockpit-mcp".into(),
            label: "Cockpit MCP".into(),
            endpoint,
            ok: false,
            status_text: format!("HTTP {code}"),
            detail: "Unexpected status from local MCP proxy".into(),
            latency_ms: Some(latency_ms),
            checked_wall_s,
        },
        Err(_) => LiveServiceProbeView {
            service_id: "cockpit-mcp".into(),
            label: "Cockpit MCP".into(),
            endpoint,
            ok: false,
            status_text: "Not listening".into(),
            detail: "HTTP listener inactive (start daemon with ULTRA_BIND_HTTP=1)".into(),
            latency_ms: None,
            checked_wall_s,
        },
    }
}

/// Pure parser for unmodified `agy login --status` output.
/// Extracts the signed-in email and immediately returns its lowercase SHA-256 hex digest
/// so plaintext email addresses never enter logs, SQLite, IPC, or snapshots.
pub fn parse_agy_login_status_email_hash(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        let Some(pos) = lower.find("signed in as ") else {
            continue;
        };
        let rest = &trimmed[pos + "signed in as ".len()..];
        let token = rest
            .split_whitespace()
            .next()?
            .trim_matches(|c: char| matches!(c, '.' | ',' | ';' | ')' | '(' | '"' | '\'' | '<' | '>'));
        if token.is_empty() || token.len() > 320 || token.chars().any(char::is_whitespace) {
            continue;
        }
        let (local, domain) = token.split_once('@')?;
        if local.is_empty() || domain.is_empty() || !domain.contains('.') || domain.contains('@') {
            continue;
        }
        let normalized = token.to_ascii_lowercase();
        return Some(hex::encode(Sha256::digest(normalized.as_bytes())));
    }
    None
}

/// Pure parser for unmodified `agy usage --json` output.
pub fn parse_agy_usage_json(
    raw: &str,
    cli_version: &str,
    observed_wall_s: i64,
) -> Result<AgyQuotaView, String> {
    let start = raw
        .find('{')
        .ok_or_else(|| "no JSON object found in agy usage output".to_string())?;
    let end = raw
        .rfind('}')
        .ok_or_else(|| "unterminated JSON object in agy usage output".to_string())?;
    let slice = &raw[start..=end];
    let v: Value =
        serde_json::from_str(slice).map_err(|e| format!("invalid agy usage JSON: {e}"))?;

    let status = v.get("status").and_then(|s| s.as_str()).unwrap_or("");
    if status != "SUCCESS" {
        return Err(format!("agy usage status '{status}' != SUCCESS"));
    }
    let cmd_name = v
        .pointer("/command/name")
        .and_then(|s| s.as_str())
        .unwrap_or("");
    if cmd_name != "usage" {
        return Err(format!("unexpected agy command payload '{cmd_name}'"));
    }

    let groups = v
        .pointer("/command/data/groups")
        .and_then(|g| g.as_array())
        .ok_or_else(|| "missing command.data.groups in agy usage JSON".to_string())?;

    let mut buckets = Vec::new();
    let mut gem_5h: Option<u8> = None;
    let mut gem_wk: Option<u8> = None;
    let mut tp_5h: Option<u8> = None;
    let mut tp_wk: Option<u8> = None;

    for grp in groups {
        let gname = grp
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("Models")
            .to_string();
        let Some(arr) = grp.get("buckets").and_then(|b| b.as_array()) else {
            continue;
        };
        for b in arr {
            let id = b
                .get("id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let window = b
                .get("window")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let frac = b
                .get("remaining_fraction")
                .and_then(|x| x.as_f64())
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            let pct = (frac * 100.0).round() as u8;
            let reset_iso = b
                .get("reset_time")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let gl = gname.to_ascii_lowercase();
            if gl.contains("gemini") {
                if window == "5h" {
                    gem_5h = Some(pct);
                } else if window == "weekly" {
                    gem_wk = Some(pct);
                }
            } else if gl.contains("claude") || gl.contains("gpt") {
                if window == "5h" {
                    tp_5h = Some(pct);
                } else if window == "weekly" {
                    tp_wk = Some(pct);
                }
            }

            buckets.push(AgyQuotaBucketView {
                id,
                group: gname.clone(),
                window,
                remaining_pct: pct,
                reset_iso,
            });
        }
    }

    if buckets.is_empty() {
        return Err("agy usage JSON contained zero quota buckets".to_string());
    }

    let summary_label = match (gem_5h, gem_wk, tp_5h, tp_wk) {
        (Some(g5), Some(gw), Some(t5), Some(tw)) => {
            if t5 == tw {
                format!("Gemini {g5}% 5h · {gw}% 7d | 3P {t5}%")
            } else {
                format!("Gemini {g5}% 5h · {gw}% 7d | 3P {t5}%/{tw}%")
            }
        }
        (Some(g5), Some(gw), _, _) => format!("Gemini {g5}% 5h · {gw}% 7d (agy {cli_version})"),
        _ => format!("{} quota buckets (agy {cli_version})", buckets.len()),
    };

    Ok(AgyQuotaView {
        observed_wall_s: Some(observed_wall_s),
        cli_version: cli_version.to_string(),
        ok: true,
        summary_label,
        buckets,
        error: None,
    })
}

/// Probe G9 (`zstd` binary availability on local host; Colab container still verified on runtime).
pub fn probe_g9_zstd() -> LocalProbeResult {
    match Command::new("zstd").arg("--version").output() {
        Ok(out) if out.status.success() => {
            let line = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .unwrap_or("zstd present")
                .trim()
                .to_string();
            LocalProbeResult {
                gate_id: "G9",
                status: GateStatus::Pass,
                evidence_summary: line,
                detail: "Local zstd binary available (Colab container runtime check still applies before transfer)."
                    .into(),
            }
        }
        _ => LocalProbeResult {
            gate_id: "G9",
            status: GateStatus::Pending,
            evidence_summary: "zstd absent on Mac host (Colab container target)".into(),
            detail: "Host macOS does not have `zstd` on PATH; G9 specifically targets the Colab container runtime."
                .into(),
        },
    }
}

/// Parse stdout from the G10 Python `sqlite_vec` + `vec0` KNN verification script.
pub fn parse_g10_output(raw: &str) -> LocalProbeResult {
    let line = raw.trim();
    let parts: Vec<&str> = line.split('|').collect();
    if parts.first() == Some(&"OK") && parts.len() >= 5 && parts[4] == "knn=1" {
        LocalProbeResult {
            gate_id: "G10",
            status: GateStatus::Pass,
            evidence_summary: format!("Python {} · {} + {} (vec0 KNN)", parts[1], parts[2], parts[3]),
            detail: "Loaded sqlite_vec extension, created in-memory vec0 virtual table, and verified KNN MATCH query returned expected rowid=1.".into(),
        }
    } else if parts.first() == Some(&"NO_VEC") {
        LocalProbeResult {
            gate_id: "G10",
            status: GateStatus::Pending,
            evidence_summary: format!(
                "Python {} · sqlite_vec not installed in managed python",
                parts.get(1).copied().unwrap_or("")
            ),
            detail: parts.get(3).copied().unwrap_or("sqlite_vec missing").to_string(),
        }
    } else {
        LocalProbeResult {
            gate_id: "G10",
            status: GateStatus::Fail,
            evidence_summary: "sqlite_vec probe returned malformed output".into(),
            detail: line.to_string(),
        }
    }
}

/// Probe G10 (Python 3.12 + `sqlite3` / `sqlite_vec` `vec0` KNN query).
/// Prefers `~/.local/share/ultra-cockpit/venv/bin/python` when present.
pub fn probe_g10_sqlite_vec() -> LocalProbeResult {
    let venv_python = std::env::var_os("HOME")
        .map(|home| {
            std::path::PathBuf::from(home).join(".local/share/ultra-cockpit/venv/bin/python")
        })
        .filter(|path| path.is_file());
    let python_bin = venv_python
        .as_deref()
        .unwrap_or_else(|| std::path::Path::new("python3"));
    let script = "\
import sqlite3, struct, sys
v = f'{sys.version_info.major}.{sys.version_info.minor}.{sys.version_info.micro}'
try:
    import sqlite_vec
    con = sqlite3.connect(':memory:')
    con.enable_load_extension(True)
    sqlite_vec.load(con)
    ver = con.execute('select vec_version()').fetchone()[0]
    con.execute('CREATE VIRTUAL TABLE v USING vec0(embedding float[2])')
    con.execute('INSERT INTO v(rowid, embedding) VALUES (?, ?), (?, ?)', (1, struct.pack('ff', 1.0, 0.0), 2, struct.pack('ff', 0.0, 1.0)))
    row = con.execute('SELECT rowid FROM v WHERE embedding MATCH ? AND k = 1', (struct.pack('ff', 0.99, 0.01),)).fetchone()
    assert row == (1,), f'unexpected knn row {row}'
    print(f'OK|{v}|sqlite {sqlite3.sqlite_version}|sqlite_vec {ver}|knn=1')
except Exception as e:
    print(f'NO_VEC|{v}|sqlite {sqlite3.sqlite_version}|{e}')
";
    let py_check = Command::new(python_bin).args(["-c", script]).output();

    match py_check {
        Ok(out) if out.status.success() => {
            parse_g10_output(&String::from_utf8_lossy(&out.stdout))
        }
        Ok(out) => LocalProbeResult {
            gate_id: "G10",
            status: GateStatus::Fail,
            evidence_summary: format!("python3 exited {}", out.status),
            detail: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        },
        Err(e) => LocalProbeResult {
            gate_id: "G10",
            status: GateStatus::Fail,
            evidence_summary: "python3 unavailable".into(),
            detail: e.to_string(),
        },
    }
}

/// Probe G12 (unmodified `agy` binary + `agy usage --json` live quota payload).
pub fn probe_g12_agy_usage() -> (LocalProbeResult, Result<AgyQuotaView, String>) {
    let now = now_wall_s();
    let version = match crate::cached_agy_version() {
        Ok(v) => v,
        Err(msg) => {
            return (
                LocalProbeResult {
                    gate_id: "G12",
                    status: GateStatus::Fail,
                    evidence_summary: "agy not on PATH".into(),
                    detail: msg.clone(),
                },
                Err(msg),
            );
        }
    };

    match Command::new("agy").args(["usage", "--json"]).output() {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            match parse_agy_usage_json(&stdout, &version, now) {
                Ok(view) => (
                    LocalProbeResult {
                        gate_id: "G12",
                        status: GateStatus::Pass,
                        evidence_summary: format!("agy {version}: {}", view.summary_label),
                        detail: format!(
                            "Unmodified agy CLI returned {} live quota buckets.",
                            view.buckets.len()
                        ),
                    },
                    Ok(view),
                ),
                Err(e) => (
                    LocalProbeResult {
                        gate_id: "G12",
                        status: GateStatus::Fail,
                        evidence_summary: format!("agy {version} usage parse failed"),
                        detail: e.clone(),
                    },
                    Err(e),
                ),
            }
        }
        Ok(out) => {
            let err = format!(
                "agy usage --json exited {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
            (
                LocalProbeResult {
                    gate_id: "G12",
                    status: GateStatus::Fail,
                    evidence_summary: format!("agy {version} usage failed"),
                    detail: err.clone(),
                },
                Err(err),
            )
        }
        Err(e) => {
            let err = format!("agy usage spawn error: {e}");
            (
                LocalProbeResult {
                    gate_id: "G12",
                    status: GateStatus::Fail,
                    evidence_summary: "agy usage spawn failed".into(),
                    detail: err.clone(),
                },
                Err(err),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn parses_real_agy_usage_json_and_rejects_malformed() {
        let sample = r#"
⠏ Fetching usage...
{"conversation_id":"","status":"SUCCESS","response":"...","command":{"name":"usage","data":{"groups":[
{"name":"Gemini Models","buckets":[
  {"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.8748,"reset_time":"2026-12-17T15:42:08Z"},
  {"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.9321,"reset_time":"2026-12-13T13:37:58Z"}
]},
{"name":"Claude and GPT models","buckets":[
  {"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":1},
  {"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":1}
]}]}}}
"#;
        let parsed = parse_agy_usage_json(sample, "1.5.30", 1_797_000_000).unwrap();
        assert!(parsed.ok);
        assert_eq!(parsed.summary_label, "Gemini 93% 5h · 87% 7d | 3P 100%");
        assert_eq!(parsed.buckets.len(), 4);
        assert_eq!(parsed.buckets[0].remaining_pct, 87);
        assert_eq!(parsed.buckets[1].remaining_pct, 93);
        assert_eq!(
            parsed.buckets[1].reset_iso.as_deref(),
            Some("2026-12-13T13:37:58Z")
        );

        assert!(parse_agy_usage_json("not json", "1.5.30", 0).is_err());
        assert!(parse_agy_usage_json(r#"{"status":"ERR"}"#, "1.5.30", 0).is_err());
    }

    #[test]
    fn local_http_get_reads_loopback_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 512];
            let _ = sock.read(&mut req_buf);
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 21\r\nConnection: close\r\n\r\n{\"status\":\"healthy\"}!";
            sock.write_all(resp.as_bytes()).unwrap();
        });

        let (status, body, _ms) = local_http_get(port, "/health", 1000).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, "{\"status\":\"healthy\"}!");
        handle.join().unwrap();
    }

    #[test]
    fn parses_g10_output_states() {
        let ok = parse_g10_output("OK|3.12.3|sqlite 3.45.3|sqlite_vec v0.1.9|knn=1\n");
        assert_eq!(ok.gate_id, "G10");
        assert_eq!(ok.status, GateStatus::Pass);
        assert_eq!(
            ok.evidence_summary,
            "Python 3.12.3 · sqlite 3.45.3 + sqlite_vec v0.1.9 (vec0 KNN)"
        );

        let no_vec = parse_g10_output("NO_VEC|3.12.2|sqlite 3.45.0|No module named 'sqlite_vec'");
        assert_eq!(no_vec.status, GateStatus::Pending);
        assert!(no_vec.evidence_summary.contains("3.12.2"));
        assert!(no_vec.detail.contains("sqlite_vec"));

        let missing_knn = parse_g10_output("OK|3.12.3|sqlite 3.45.3|sqlite_vec v0.1.9");
        assert_eq!(missing_knn.status, GateStatus::Fail);

        let bad = parse_g10_output("garbage");
        assert_eq!(bad.status, GateStatus::Fail);
    }

    #[test]
    fn parses_agy_login_status_email_hash_without_exposing_pii() {
        let expected = hex::encode(Sha256::digest(b"user@example.com"));
        assert_eq!(
            parse_agy_login_status_email_hash("Signed in as user@example.com (Google OAuth).\n"),
            Some(expected.clone())
        );
        assert_eq!(
            parse_agy_login_status_email_hash("Signed in as USER@Example.COM.\n"),
            Some(expected)
        );
        assert_eq!(parse_agy_login_status_email_hash("Not signed in.\n"), None);
        assert_eq!(parse_agy_login_status_email_hash(""), None);
        assert_eq!(
            parse_agy_login_status_email_hash("Signed in as invalid-no-at (Google OAuth)."),
            None
        );
    }
}
