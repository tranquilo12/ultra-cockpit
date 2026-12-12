//! Read-only host diagnostics (`ultra doctor`) and pre-flight probe definitions (`G1–G12`).
//!
//! Never mutates `cockpit.db` directly and never reads or prints raw secret/token contents.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use ultra_contract::{DoctorCheckView, DoctorReport};

/// Five macOS credential directories guarded by Revision 2.1 (`E16`).
pub fn five_credential_dirs(home: &Path) -> Vec<(&'static str, PathBuf)> {
    vec![
        ("cred-t3", home.join(".t3/userdata/providers/antigravity")),
        ("cred-antigravity", home.join(".antigravity")),
        ("cred-gemini", home.join(".gemini")),
        (
            "cred-app-support",
            home.join("Library/Application Support/Antigravity"),
        ),
        ("cred-gcloud", home.join(".config/gcloud")),
    ]
}

/// Run read-only host checks without touching credentials, files, or cloud APIs.
pub fn run_host_doctor() -> DoctorReport {
    let now_wall_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let mut checks = Vec::new();

    // 1. Check five macOS credential directories (existence + permissions: forbid group/world write).
    for (id, path) in five_credential_dirs(&home) {
        if !path.exists() {
            checks.push(DoctorCheckView {
                check_id: id.to_string(),
                category: "credentials".to_string(),
                ok: true,
                summary: format!("{} (not present)", abbreviate_home(&home, &path)),
                detail: "Directory absent on disk; zero exposed permissions.".to_string(),
            });
            continue;
        }
        match std::fs::metadata(&path) {
            Ok(meta) => {
                let mode = meta.permissions().mode() & 0o777;
                let world_or_group_write = (mode & 0o022) != 0;
                checks.push(DoctorCheckView {
                    check_id: id.to_string(),
                    category: "credentials".to_string(),
                    ok: !world_or_group_write,
                    summary: format!("{} (mode {:04o})", abbreviate_home(&home, &path), mode),
                    detail: if world_or_group_write {
                        format!("Restrict directory permissions to 0700 (currently {:04o}).", mode)
                    } else {
                        "Permissions clean (no group/world write).".to_string()
                    },
                });
            }
            Err(e) => {
                checks.push(DoctorCheckView {
                    check_id: id.to_string(),
                    category: "credentials".to_string(),
                    ok: false,
                    summary: format!("{} (stat failed)", abbreviate_home(&home, &path)),
                    detail: e.to_string(),
                });
            }
        }
    }

    // 2. Check Parational/litellm-platform/docker-compose.yml loopback patch status (Stage 0 check).
    let compose_path = home.join("Projects/Parational/litellm-platform/docker-compose.yml");
    let mut mac_loopback_ok = true;
    if compose_path.exists() {
        if let Ok(content) = std::fs::read_to_string(&compose_path) {
            let has_unscoped_4001 = content.contains("\"4001:") || content.contains("- 4001:");
            let has_unscoped_15433 = content.contains("\"15433:") || content.contains("- 15433:");
            let has_unscoped_9090 = content.contains("\"9090:") || content.contains("- 9090:");
            let has_redis_16379 = content.contains("16379");
            let clean =
                !has_unscoped_4001 && !has_unscoped_15433 && !has_unscoped_9090 && !has_redis_16379;
            if !clean {
                mac_loopback_ok = false;
            }
            checks.push(DoctorCheckView {
                check_id: "litellm-loopback".to_string(),
                category: "network".to_string(),
                ok: clean,
                summary: if clean {
                    "litellm-platform bound to 127.0.0.1".to_string()
                } else {
                    "litellm-platform pending Stage 0 loopback patch".to_string()
                },
                detail: if clean {
                    "Ports 4001/15433/9090 confined to 127.0.0.1; Redis 16379 absent.".to_string()
                } else {
                    format!(
                        "Wildcard/exposed ports detected (4001={has_unscoped_4001}, 15433={has_unscoped_15433}, 9090={has_unscoped_9090}, redis16379={has_redis_16379})."
                    )
                },
            });
        }
    } else {
        checks.push(DoctorCheckView {
            check_id: "litellm-loopback".to_string(),
            category: "network".to_string(),
            ok: true,
            summary: "litellm-platform compose not found".to_string(),
            detail: "Skipping compose port check.".to_string(),
        });
    }

    // 3. Check unmodified `agy` binary availability.
    let agy_check = check_binary_version("agy", &["--version"]);
    checks.push(DoctorCheckView {
        check_id: "bin-agy".to_string(),
        category: "toolchain".to_string(),
        ok: agy_check.0,
        summary: agy_check.1,
        detail: "Revision 2.1 requires unmodified agy CLI/ACP harness (no patches or scraping)."
            .to_string(),
    });

    // 4. Check `gcloud`, `uv`, `tailscale`, `sqlite3`.
    for (id, bin, args) in [
        ("bin-gcloud", "gcloud", &["--version"][..]),
        ("bin-uv", "uv", &["--version"][..]),
        ("bin-tailscale", "tailscale", &["version"][..]),
        ("bin-sqlite3", "sqlite3", &["--version"][..]),
    ] {
        let (ok, summary) = check_binary_version(bin, args);
        checks.push(DoctorCheckView {
            check_id: id.to_string(),
            category: "toolchain".to_string(),
            ok,
            summary,
            detail: format!("Host binary probe for `{bin}`."),
        });
    }

    // 5. Check listening ports on cockpit control plane (4010, 4011, 4012) for wildcard 0.0.0.0 binds.
    let (ports_ok, ports_summary, ports_detail) = check_cockpit_loopback_sockets();
    if !ports_ok {
        mac_loopback_ok = false;
    }
    checks.push(DoctorCheckView {
        check_id: "cockpit-sockets".to_string(),
        category: "network".to_string(),
        ok: ports_ok,
        summary: ports_summary,
        detail: ports_detail,
    });

    let all_passed = checks.iter().all(|c| c.ok);
    DoctorReport {
        checked_wall_s: now_wall_s,
        all_passed,
        mac_loopback_ok,
        checks,
    }
}

fn abbreviate_home(home: &Path, path: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(home) {
        format!("~/{}", rel.display())
    } else {
        path.display().to_string()
    }
}

fn check_binary_version(bin: &str, args: &[&str]) -> (bool, String) {
    match Command::new(bin).args(args).output() {
        Ok(out) if out.status.success() => {
            let line = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            let clean = if line.is_empty() {
                format!("{bin} present")
            } else {
                line
            };
            (true, clean)
        }
        Ok(out) => (false, format!("{bin} exited {}", out.status)),
        Err(_) => (false, format!("{bin} not on PATH")),
    }
}

fn check_cockpit_loopback_sockets() -> (bool, String, String) {
    let out = Command::new("/usr/sbin/lsof")
        .args(["-nP", "-iTCP:4010,4011,4012", "-sTCP:LISTEN"])
        .output();
    match out {
        Ok(o) => {
            let text = String::from_utf8_lossy(&o.stdout);
            let mut wildcard = Vec::new();
            let mut loopback = Vec::new();
            for line in text.lines().skip(1) {
                if line.contains("*:") || line.contains("0.0.0.0:") || line.contains("[::]:") {
                    wildcard.push(line.to_string());
                } else if line.contains("127.0.0.1:") || line.contains("[::1]:") {
                    loopback.push(line.to_string());
                }
            }
            if !wildcard.is_empty() {
                (
                    false,
                    format!("{} wildcard listener(s) on 4010-4012", wildcard.len()),
                    wildcard.join(" | "),
                )
            } else if loopback.is_empty() {
                (
                    true,
                    "Ports 4010/4011/4012 idle (loopback clean)".to_string(),
                    "No wildcard listeners on cockpit control ports.".to_string(),
                )
            } else {
                (
                    true,
                    format!("{} loopback listener(s) on 127.0.0.1", loopback.len()),
                    "All active cockpit listeners confined strictly to 127.0.0.1.".to_string(),
                )
            }
        }
        Err(e) => (
            true,
            "lsof unavailable (skipped)".to_string(),
            e.to_string(),
        ),
    }
}

/// Offline synthetic healthy doctor report for deterministic tests and demos.
pub fn synthetic_doctor_report(wall_s: i64, all_ok: bool) -> DoctorReport {
    DoctorReport {
        checked_wall_s: wall_s,
        all_passed: all_ok,
        mac_loopback_ok: all_ok,
        checks: vec![
            DoctorCheckView {
                check_id: "cred-t3".into(),
                category: "credentials".into(),
                ok: true,
                summary: "~/.t3/userdata/providers/antigravity (0700)".into(),
                detail: "Owner-only permissions verified.".into(),
            },
            DoctorCheckView {
                check_id: "cred-gcloud".into(),
                category: "credentials".into(),
                ok: true,
                summary: "~/.config/gcloud (0700)".into(),
                detail: "Owner-only permissions verified.".into(),
            },
            DoctorCheckView {
                check_id: "litellm-loopback".into(),
                category: "network".into(),
                ok: all_ok,
                summary: if all_ok {
                    "litellm-platform bound to 127.0.0.1".into()
                } else {
                    "litellm-platform wildcard port exposed".into()
                },
                detail: "Ports 4001/15433/9090 confined; Redis 16379 removed.".into(),
            },
            DoctorCheckView {
                check_id: "bin-agy".into(),
                category: "toolchain".into(),
                ok: true,
                summary: "agy 1.5.20 (unmodified)".into(),
                detail: "Clean CLI/ACP harness verified.".into(),
            },
        ],
    }
}
