//! Read-only host diagnostics (`ultra doctor`) and pre-flight probe definitions (`G1–G12`).
//!
//! Never mutates `cockpit.db` directly and never reads or prints raw secret/token contents.

pub mod probes;

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ultra_contract::{DoctorCheckView, DoctorReport, GateStatus};

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileFingerprint {
    resolved_path: PathBuf,
    dev: u64,
    ino: u64,
    mtime_sec: i64,
    mtime_nsec: i64,
    size: u64,
}

#[derive(Debug, Clone)]
struct CachedBinVersion {
    fp: FileFingerprint,
    ok: bool,
    summary: String,
}

#[derive(Debug, Clone)]
struct CachedComposeCheck {
    fp: Option<FileFingerprint>,
    ok: bool,
    mac_loopback_ok: bool,
    summary: String,
    detail: String,
}

#[derive(Debug, Clone)]
struct CachedSocketCheck {
    pcb_count: Option<i64>,
    checked_at: Instant,
    ports_ok: bool,
    summary: String,
    detail: String,
}

/// The longest that a tool can take to print its version.
const BIN_VERSION_TIMEOUT: Duration = Duration::from_secs(5);
/// The most of an answer that is kept. Only its first line is used.
const BIN_VERSION_OUTPUT_MAX: usize = 4_096;

type CredDirsEntry = (&'static str, PathBuf, String);
type CredDirsCache = (PathBuf, Vec<CredDirsEntry>);

static BIN_CACHE: OnceLock<RwLock<HashMap<String, CachedBinVersion>>> = OnceLock::new();
static L2_LOADED: OnceLock<()> = OnceLock::new();
static COMPOSE_CACHE: OnceLock<RwLock<CachedComposeCheck>> = OnceLock::new();
static SOCKET_CACHE: OnceLock<RwLock<Option<CachedSocketCheck>>> = OnceLock::new();
static CRED_DIRS_CACHE: OnceLock<CredDirsCache> = OnceLock::new();

fn bin_cache() -> &'static RwLock<HashMap<String, CachedBinVersion>> {
    let map = BIN_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    L2_LOADED.get_or_init(|| {
        load_l2_bin_cache(map);
    });
    map
}

fn l2_cache_path() -> PathBuf {
    // SAFETY: `getuid()` has no preconditions.
    let uid = unsafe { libc::getuid() };
    std::env::temp_dir().join(format!("ultra-bin-cache-{uid}.tsv"))
}

fn load_l2_bin_cache(map: &RwLock<HashMap<String, CachedBinVersion>>) {
    let path = l2_cache_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(mut guard) = map.write() else {
        return;
    };
    for line in text.lines() {
        let mut parts = line.split('\t');
        let (Some(bin), Some(rp), Some(dev_s), Some(ino_s), Some(ms_s), Some(mn_s), Some(sz_s), Some(ok_s), Some(sum)) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            continue;
        };
        if let (Ok(dev), Ok(ino), Ok(mtime_sec), Ok(mtime_nsec), Ok(size)) = (
            dev_s.parse::<u64>(),
            ino_s.parse::<u64>(),
            ms_s.parse::<i64>(),
            mn_s.parse::<i64>(),
            sz_s.parse::<u64>(),
        ) {
            guard.insert(
                bin.to_string(),
                CachedBinVersion {
                    fp: FileFingerprint {
                        resolved_path: PathBuf::from(rp),
                        dev,
                        ino,
                        mtime_sec,
                        mtime_nsec,
                        size,
                    },
                    ok: ok_s == "1",
                    summary: sum.to_string(),
                },
            );
        }
    }
}

fn persist_l2_bin_cache(map: &RwLock<HashMap<String, CachedBinVersion>>) {
    let Ok(guard) = map.read() else {
        return;
    };
    let mut out = String::new();
    for (bin, entry) in guard.iter() {
        let clean_sum = entry.summary.replace(['\t', '\n', '\r'], " ");
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            bin,
            entry.fp.resolved_path.display(),
            entry.fp.dev,
            entry.fp.ino,
            entry.fp.mtime_sec,
            entry.fp.mtime_nsec,
            entry.fp.size,
            if entry.ok { "1" } else { "0" },
            clean_sum
        ));
    }
    let path = l2_cache_path();
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, out).is_ok() {
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        let _ = std::fs::rename(&tmp, &path);
    }
}

fn resolve_binary_in_path(bin: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.push(home.join("google-cloud-sdk/bin"));
        dirs.push(home.join(".local/bin"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.push(PathBuf::from("/usr/bin"));

    for d in dirs {
        let cand = d.join(bin);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn fingerprint_file(path: &Path) -> Option<FileFingerprint> {
    let resolved_path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let meta = std::fs::metadata(&resolved_path).ok()?;
    Some(FileFingerprint {
        resolved_path,
        dev: meta.dev(),
        ino: meta.ino(),
        mtime_sec: meta.mtime(),
        mtime_nsec: meta.mtime_nsec(),
        size: meta.size(),
    })
}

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

fn cached_credential_dirs(home: &Path) -> Cow<'static, [CredDirsEntry]> {
    let cached = CRED_DIRS_CACHE.get_or_init(|| {
        let init_home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let items = five_credential_dirs(&init_home)
            .into_iter()
            .map(|(id, p)| {
                let lbl = abbreviate_home(&init_home, &p);
                (id, p, lbl)
            })
            .collect();
        (init_home, items)
    });
    if cached.0 == home {
        Cow::Borrowed(&cached.1)
    } else {
        let items = five_credential_dirs(home)
            .into_iter()
            .map(|(id, p)| {
                let lbl = abbreviate_home(home, &p);
                (id, p, lbl)
            })
            .collect();
        Cow::Owned(items)
    }
}

fn metadata_matches_fp(meta: &std::fs::Metadata, fp: &FileFingerprint) -> bool {
    meta.dev() == fp.dev
        && meta.ino() == fp.ino
        && meta.mtime() == fp.mtime_sec
        && meta.mtime_nsec() == fp.mtime_nsec
        && meta.size() == fp.size
}

fn check_compose_cached(home: &Path) -> (bool, DoctorCheckView) {
    let compose_path = home.join("Projects/Parational/litellm-platform/docker-compose.yml");
    if let Some(cache) = COMPOSE_CACHE.get()
        && let Ok(guard) = cache.read()
    {
        let hit_valid = match guard.fp {
            Some(ref cached_fp) => std::fs::metadata(&cached_fp.resolved_path)
                .map(|m| metadata_matches_fp(&m, cached_fp))
                .unwrap_or(false),
            None => std::fs::metadata(&compose_path).is_err(),
        };
        if hit_valid {
            return (
                guard.mac_loopback_ok,
                DoctorCheckView {
                    check_id: "litellm-loopback".to_string(),
                    category: "network".to_string(),
                    ok: guard.ok,
                    summary: guard.summary.clone(),
                    detail: guard.detail.clone(),
                },
            );
        }
    }
    let fp = fingerprint_file(&compose_path);

    let mut mac_loopback_ok = true;
    let view = if fp.is_some() {
        match std::fs::read_to_string(&compose_path) {
            Ok(content) => {
                let has_unscoped_4001 =
                    content.contains("\"4001:") || content.contains("- 4001:");
                let has_unscoped_15433 =
                    content.contains("\"15433:") || content.contains("- 15433:");
                let has_unscoped_9090 =
                    content.contains("\"9090:") || content.contains("- 9090:");
                let has_redis_16379 = content.contains("16379");
                let clean = !has_unscoped_4001
                    && !has_unscoped_15433
                    && !has_unscoped_9090
                    && !has_redis_16379;
                if !clean {
                    mac_loopback_ok = false;
                }
                DoctorCheckView {
                    check_id: "litellm-loopback".to_string(),
                    category: "network".to_string(),
                    ok: clean,
                    summary: if clean {
                        "litellm-platform bound to 127.0.0.1".to_string()
                    } else {
                        "litellm-platform pending Stage 0 loopback patch".to_string()
                    },
                    detail: if clean {
                        "Ports 4001/15433/9090 confined to 127.0.0.1; Redis 16379 absent."
                            .to_string()
                    } else {
                        format!(
                            "Wildcard/exposed ports detected (4001={has_unscoped_4001}, 15433={has_unscoped_15433}, 9090={has_unscoped_9090}, redis16379={has_redis_16379})."
                        )
                    },
                }
            }
            Err(e) => {
                mac_loopback_ok = false;
                DoctorCheckView {
                    check_id: "litellm-loopback".to_string(),
                    category: "network".to_string(),
                    ok: false,
                    summary: "litellm-platform compose unreadable".to_string(),
                    detail: e.to_string(),
                }
            }
        }
    } else {
        DoctorCheckView {
            check_id: "litellm-loopback".to_string(),
            category: "network".to_string(),
            ok: true,
            summary: "litellm-platform compose not found".to_string(),
            detail: "Skipping compose port check.".to_string(),
        }
    };

    let cell = COMPOSE_CACHE.get_or_init(|| {
        RwLock::new(CachedComposeCheck {
            fp: None,
            ok: true,
            mac_loopback_ok: true,
            summary: String::new(),
            detail: String::new(),
        })
    });
    if let Ok(mut guard) = cell.write() {
        *guard = CachedComposeCheck {
            fp,
            ok: view.ok,
            mac_loopback_ok,
            summary: view.summary.clone(),
            detail: view.detail.clone(),
        };
    }
    (mac_loopback_ok, view)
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
    let mut checks = Vec::with_capacity(12);

    let specs: [(&str, &str, &[&str], &str); 5] = [
        (
            "bin-agy",
            "agy",
            &["--version"],
            "Revision 2.1 requires unmodified agy CLI/ACP harness (no patches or scraping).",
        ),
        ("bin-gcloud", "gcloud", &["--version"], "Host binary probe for `gcloud`."),
        ("bin-uv", "uv", &["--version"], "Host binary probe for `uv`."),
        (
            "bin-tailscale",
            "tailscale",
            &["version"],
            "Host binary probe for `tailscale`.",
        ),
        (
            "bin-sqlite3",
            "sqlite3",
            &["--version"],
            "Host binary probe for `sqlite3`.",
        ),
    ];

    // Pre-probe L1/L2 stat cache & socket cache so warm doctor avoids ALL thread spawns!
    let mut bin_hits: [Option<(bool, String)>; 5] = [None, None, None, None, None];
    let mut all_bins_hit = true;
    for (idx, &(_, bin, _, _)) in specs.iter().enumerate() {
        bin_hits[idx] = try_binary_version_l1_hit(bin);
        if bin_hits[idx].is_none() {
            all_bins_hit = false;
        }
    }
    let cached_sockets = try_cockpit_sockets_cached();

    let (cred_and_compose, tool_results, (ports_ok, ports_summary, ports_detail)) =
        if all_bins_hit {
            let mut local_checks = Vec::with_capacity(6);
            let mut loopback_ok = true;
            for (id, path, abbrev) in cached_credential_dirs(&home).iter() {
                local_checks.push(check_cred_dir(id, path, abbrev));
            }
            let (cmp_ok, compose_view) = check_compose_cached(&home);
            if !cmp_ok {
                loopback_ok = false;
            }
            local_checks.push(compose_view);

            let tools: Vec<DoctorCheckView> = specs
                .iter()
                .enumerate()
                .map(|(i, &(id, _, _, detail))| {
                    let (ok, summary) = bin_hits[i].clone().unwrap_or((false, String::new()));
                    DoctorCheckView {
                        check_id: id.to_string(),
                        category: "toolchain".to_string(),
                        ok,
                        summary,
                        detail: detail.to_string(),
                    }
                })
                .collect();
            let sock_res = cached_sockets.unwrap_or_else(check_cockpit_loopback_sockets);
            ((loopback_ok, local_checks), tools, sock_res)
        } else {
            std::thread::scope(|s| {
                let sock_handle = if cached_sockets.is_none() {
                    Some(s.spawn(check_cockpit_loopback_sockets))
                } else {
                    None
                };
                let mut miss_handles = Vec::with_capacity(5);
                for (i, &(id, bin, args, detail)) in specs.iter().enumerate() {
                    if bin_hits[i].is_none() {
                        miss_handles.push((
                            i,
                            s.spawn(move || {
                                let (ok, summary) = check_binary_version_cached(bin, args);
                                DoctorCheckView {
                                    check_id: id.to_string(),
                                    category: "toolchain".to_string(),
                                    ok,
                                    summary,
                                    detail: detail.to_string(),
                                }
                            }),
                        ));
                    }
                }

                let mut local_checks = Vec::with_capacity(6);
                let mut loopback_ok = true;
                for (id, path, abbrev) in cached_credential_dirs(&home).iter() {
                    local_checks.push(check_cred_dir(id, path, abbrev));
                }
                let (cmp_ok, compose_view) = check_compose_cached(&home);
                if !cmp_ok {
                    loopback_ok = false;
                }
                local_checks.push(compose_view);

                let mut tools_opt: [Option<DoctorCheckView>; 5] = [None, None, None, None, None];
                for (i, &(id, _, _, detail)) in specs.iter().enumerate() {
                    if let Some((ok, summary)) = bin_hits[i].take() {
                        tools_opt[i] = Some(DoctorCheckView {
                            check_id: id.to_string(),
                            category: "toolchain".to_string(),
                            ok,
                            summary,
                            detail: detail.to_string(),
                        });
                    }
                }
                for (i, h) in miss_handles {
                    if let Ok(view) = h.join() {
                        tools_opt[i] = Some(view);
                    }
                }
                let tools: Vec<DoctorCheckView> = tools_opt.into_iter().flatten().collect();
                let sock_res = match sock_handle {
                    Some(h) => h.join().unwrap_or_else(|_| check_cockpit_loopback_sockets()),
                    None => cached_sockets.unwrap_or_else(check_cockpit_loopback_sockets),
                };
                ((loopback_ok, local_checks), tools, sock_res)
            })
        };

    let mut mac_loopback_ok = cred_and_compose.0;
    checks.extend(cred_and_compose.1);
    checks.extend(tool_results);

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

fn check_cred_dir(id: &str, path: &Path, abbrev: &str) -> DoctorCheckView {
    match std::fs::metadata(path) {
        Ok(meta) => {
            let mode = meta.permissions().mode() & 0o777;
            let world_or_group_write = (mode & 0o022) != 0;
            DoctorCheckView {
                check_id: id.to_string(),
                category: "credentials".to_string(),
                ok: !world_or_group_write,
                summary: format!("{abbrev} (mode {mode:04o})"),
                detail: if world_or_group_write {
                    format!("Restrict directory permissions to 0700 (currently {mode:04o}).")
                } else {
                    "Permissions clean (no group/world write).".to_string()
                },
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => DoctorCheckView {
            check_id: id.to_string(),
            category: "credentials".to_string(),
            ok: true,
            summary: format!("{abbrev} (not present)"),
            detail: "Directory absent on disk; zero exposed permissions.".to_string(),
        },
        Err(e) => DoctorCheckView {
            check_id: id.to_string(),
            category: "credentials".to_string(),
            ok: false,
            summary: format!("{abbrev} (stat failed)"),
            detail: e.to_string(),
        },
    }
}

/// Fast single-stat L1/L2 binary check without `$PATH` scan or `canonicalize()`.
fn try_binary_version_l1_hit(bin: &str) -> Option<(bool, String)> {
    let cache = bin_cache();
    let guard = cache.read().ok()?;
    let hit = guard.get(bin)?;
    let meta = std::fs::metadata(&hit.fp.resolved_path).ok()?;
    if metadata_matches_fp(&meta, &hit.fp) {
        Some((hit.ok, hit.summary.clone()))
    } else {
        None
    }
}

/// Fast zero-spawn `agy --version` helper backed by the stat-inode binary cache.
pub fn cached_agy_version() -> Result<String, String> {
    let (ok, summary) = check_binary_version_cached("agy", &["--version"]);
    if ok {
        Ok(summary)
    } else {
        Err(summary)
    }
}

fn check_binary_version_cached(bin: &str, args: &[&str]) -> (bool, String) {
    if let Some(hit) = try_binary_version_l1_hit(bin) {
        return hit;
    }
    let Some(resolved) = resolve_binary_in_path(bin) else {
        return (false, format!("{bin} not on PATH"));
    };
    let Some(fp) = fingerprint_file(&resolved) else {
        return check_binary_version_uncached(bin, &resolved, args, BIN_VERSION_TIMEOUT)
            .unwrap_or_else(|| no_answer(bin));
    };

    let cache = bin_cache();
    if let Ok(guard) = cache.read()
        && let Some(hit) = guard.get(bin)
        && hit.fp == fp
    {
        return (hit.ok, hit.summary.clone());
    }

    // Zero-spawn fast path for Google Cloud SDK: read <sdk_root>/VERSION directly (~10 us vs 2.8 s Python boot).
    let sdk_version = (bin == "gcloud")
        .then(|| read_gcloud_sdk_version(&fp.resolved_path))
        .flatten();
    let checked = match sdk_version {
        Some(version) => Some((true, format!("Google Cloud SDK {version}"))),
        None => check_binary_version_uncached(bin, &fp.resolved_path, args, BIN_VERSION_TIMEOUT),
    };
    // A late answer is not cached: one slow start must not mark the binary as broken.
    let Some((ok, summary)) = checked else {
        return no_answer(bin);
    };

    if let Ok(mut guard) = cache.write() {
        guard.insert(
            bin.to_string(),
            CachedBinVersion {
                fp,
                ok,
                summary: summary.clone(),
            },
        );
    }
    persist_l2_bin_cache(cache);
    (ok, summary)
}

pub fn read_gcloud_sdk_version(gcloud_bin_path: &Path) -> Option<String> {
    // `<sdk_root>/bin/gcloud` -> `<sdk_root>/VERSION`
    let sdk_root = gcloud_bin_path.parent()?.parent()?;
    let ver_path = sdk_root.join("VERSION");
    let raw = std::fs::read_to_string(ver_path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// `None` if the tool did not answer within `timeout`. That says nothing lasting about the
/// binary.
fn check_binary_version_uncached(
    bin: &str,
    path: &Path,
    args: &[&str],
    timeout: Duration,
) -> Option<(bool, String)> {
    let ran = output_within(Command::new(path).args(args), timeout);
    Some(match ran {
        Ok(Some((status, stdout))) if status.success() => {
            let line = String::from_utf8_lossy(&stdout)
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
        Ok(Some((status, _))) => (false, format!("{bin} exited {status}")),
        Ok(None) => return None,
        Err(_) => (false, format!("{bin} not on PATH")),
    })
}

fn no_answer(bin: &str) -> (bool, String) {
    let seconds = BIN_VERSION_TIMEOUT.as_secs();
    (false, format!("{bin} did not answer within {seconds} s"))
}

/// The exit status of `command` and the start of its standard output. `None` if it did not exit
/// within `timeout`; it is then killed and reaped.
///
/// The read never blocks, so a grandchild that keeps the pipe open cannot hold the caller.
fn output_within(
    command: &mut Command,
    timeout: Duration,
) -> std::io::Result<Option<(ExitStatus, Vec<u8>)>> {
    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdout = child.stdout.take();
    if let Some(pipe) = &stdout
        && set_nonblocking(pipe.as_raw_fd()).is_err()
    {
        // A read could then block without a limit: end the child, and give no answer.
        let _ = child.kill();
        let _ = child.wait();
        return Ok(None);
    }
    let mut output = Vec::new();
    let mut chunk = [0_u8; 1_024];
    loop {
        // Ask for the exit first: what the child wrote before it is in the pipe by then.
        let status = child.try_wait();
        if let Some(pipe) = stdout.as_mut() {
            // A bounded number of reads, so that a child that never stops writing cannot hide
            // the deadline.
            for _ in 0..64 {
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        let room = BIN_VERSION_OUTPUT_MAX.saturating_sub(output.len());
                        output.extend_from_slice(&chunk[..read.min(room)]);
                    }
                }
            }
        }
        match status {
            Ok(Some(status)) => return Ok(Some((status, output))),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(2)),
            ended => {
                // Both calls fail only if the child is gone already.
                let _ = child.kill();
                let _ = child.wait();
                return ended.map(|_| None);
            }
        }
    }
}

fn set_nonblocking(fd: std::os::fd::RawFd) -> std::io::Result<()> {
    // SAFETY: `fd` stays open for both calls, and neither command takes a pointer.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: as above.
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn abbreviate_home(home: &Path, path: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(home) {
        format!("~/{}", rel.display())
    } else {
        path.display().to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TcpListenerEntry {
    pub pid: i32,
    pub port: u16,
    pub is_wildcard: bool,
    pub is_loopback: bool,
    pub addr_label: String,
}

#[cfg(target_os = "macos")]
mod mac_libproc {
    use super::TcpListenerEntry;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PROC_ALL_PIDS: u32 = 1;
    const PROC_UID_ONLY: u32 = 4;
    const PROC_PIDLISTFDS: i32 = 1;
    const PROC_PIDFDSOCKETINFO: i32 = 3;
    const PROX_FDTYPE_SOCKET: u32 = 2;

    // Verified against macOS SDK <sys/proc_info.h> on arm64:
    const SIZEOF_PROC_FDINFO: usize = 8;
    const SIZEOF_SOCKET_FDINFO: usize = 792;
    const OFF_SOI_KIND: usize = 256;
    const OFF_INSI_LPORT: usize = 268;
    const OFF_INSI_VFLAG: usize = 288;
    const OFF_INSI_LADDR_V6: usize = 312;
    const OFF_INSI_LADDR_V4: usize = 324;
    const OFF_TCPSI_STATE: usize = 344;

    const SOCKINFO_TCP: i32 = 2;
    const TSI_S_LISTEN: i32 = 1;
    const INI_IPV4: u8 = 1;
    const INI_IPV6: u8 = 2;

    unsafe extern "C" {
        fn proc_listpids(
            r#type: u32,
            typeinfo: u32,
            buffer: *mut c_void,
            buffersize: libc::c_int,
        ) -> libc::c_int;
        fn proc_pidinfo(
            pid: libc::c_int,
            flavor: libc::c_int,
            arg: u64,
            buffer: *mut c_void,
            buffersize: libc::c_int,
        ) -> libc::c_int;
        fn proc_pidfdinfo(
            pid: libc::c_int,
            fd: libc::c_int,
            flavor: libc::c_int,
            buffer: *mut c_void,
            buffersize: libc::c_int,
        ) -> libc::c_int;
    }

    pub fn read_tcp_pcbcount() -> Option<i64> {
        let mut count: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>();
        // SAFETY: `c"net.inet.tcp.pcbcount"` is static NUL-terminated; `count` is sized for `c_int`.
        let rc = unsafe {
            libc::sysctlbyname(
                c"net.inet.tcp.pcbcount".as_ptr(),
                (&mut count as *mut libc::c_int).cast::<c_void>(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 {
            Some(i64::from(count))
        } else {
            None
        }
    }

    pub fn inspect_tcp_listeners(target_ports: &[u16]) -> Vec<TcpListenerEntry> {
        // SAFETY: `geteuid()`/`getuid()` have no preconditions. Non-root only needs own-UID PIDs
        // (other UIDs fail `proc_pidinfo(PROC_PIDLISTFDS)` with EPERM anyway).
        let (list_type, type_info) = unsafe {
            if libc::geteuid() == 0 {
                (PROC_ALL_PIDS, 0u32)
            } else {
                (PROC_UID_ONLY, libc::getuid())
            }
        };
        let mut pids = vec![0i32; 4096];
        let buf_bytes = (pids.len() * std::mem::size_of::<i32>()) as libc::c_int;
        // SAFETY: `pids` buffer capacity matches `buf_bytes`.
        let mut got_bytes = unsafe {
            proc_listpids(
                list_type,
                type_info,
                pids.as_mut_ptr().cast::<c_void>(),
                buf_bytes,
            )
        };
        if got_bytes >= buf_bytes {
            let needed = unsafe { proc_listpids(list_type, type_info, std::ptr::null_mut(), 0) };
            if needed > 0 {
                let cap = (needed as usize / std::mem::size_of::<i32>()) + 128;
                pids.resize(cap, 0);
                got_bytes = unsafe {
                    proc_listpids(
                        list_type,
                        type_info,
                        pids.as_mut_ptr().cast::<c_void>(),
                        (pids.len() * std::mem::size_of::<i32>()) as libc::c_int,
                    )
                };
            }
        }
        if got_bytes <= 0 {
            return Vec::new();
        }
        let n_pids = (got_bytes as usize) / std::mem::size_of::<i32>();
        let valid_pids: Vec<i32> = pids[..n_pids].iter().copied().filter(|&p| p > 0).collect();
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(8)
            .clamp(1, 8);
        if valid_pids.len() < 64 || workers == 1 {
            let mut fd_buf = vec![0u8; 2048 * SIZEOF_PROC_FDINFO];
            let mut sock_buf = [0u8; SIZEOF_SOCKET_FDINFO];
            let mut out = Vec::new();
            scan_pid_slice(&valid_pids, target_ports, &mut fd_buf, &mut sock_buf, &mut out);
            return out;
        }
        let next_idx = AtomicUsize::new(0);
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    s.spawn(|| {
                        let mut fd_buf = vec![0u8; 2048 * SIZEOF_PROC_FDINFO];
                        let mut sock_buf = [0u8; SIZEOF_SOCKET_FDINFO];
                        let mut local_out = Vec::new();
                        loop {
                            let start = next_idx.fetch_add(8, Ordering::Relaxed);
                            if start >= valid_pids.len() {
                                break;
                            }
                            let end = (start + 8).min(valid_pids.len());
                            scan_pid_slice(
                                &valid_pids[start..end],
                                target_ports,
                                &mut fd_buf,
                                &mut sock_buf,
                                &mut local_out,
                            );
                        }
                        local_out
                    })
                })
                .collect();
            let mut out = Vec::new();
            for h in handles {
                if let Ok(mut part) = h.join() {
                    out.append(&mut part);
                }
            }
            out
        })
    }

    fn scan_pid_slice(
        pids: &[i32],
        target_ports: &[u16],
        fd_buf: &mut Vec<u8>,
        sock_buf: &mut [u8; SIZEOF_SOCKET_FDINFO],
        out: &mut Vec<TcpListenerEntry>,
    ) {

        for &pid in pids {
            // SAFETY: reading fd list into pre-allocated `fd_buf`.
            let mut got_fd_bytes = unsafe {
                proc_pidinfo(
                    pid,
                    PROC_PIDLISTFDS,
                    0,
                    fd_buf.as_mut_ptr().cast::<c_void>(),
                    fd_buf.len() as libc::c_int,
                )
            };
            if got_fd_bytes <= 0 {
                continue;
            }
            if got_fd_bytes as usize >= fd_buf.len() {
                let exact =
                    unsafe { proc_pidinfo(pid, PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
                if exact > fd_buf.len() as libc::c_int {
                    fd_buf.resize(exact as usize + SIZEOF_PROC_FDINFO * 32, 0);
                    got_fd_bytes = unsafe {
                        proc_pidinfo(
                            pid,
                            PROC_PIDLISTFDS,
                            0,
                            fd_buf.as_mut_ptr().cast::<c_void>(),
                            fd_buf.len() as libc::c_int,
                        )
                    };
                }
            }
            if got_fd_bytes <= 0 {
                continue;
            }
            let n_fds = (got_fd_bytes as usize) / SIZEOF_PROC_FDINFO;
            for i in 0..n_fds {
                let off = i * SIZEOF_PROC_FDINFO;
                let fd = i32::from_ne_bytes([
                    fd_buf[off],
                    fd_buf[off + 1],
                    fd_buf[off + 2],
                    fd_buf[off + 3],
                ]);
                let fdtype = u32::from_ne_bytes([
                    fd_buf[off + 4],
                    fd_buf[off + 5],
                    fd_buf[off + 6],
                    fd_buf[off + 7],
                ]);
                if fdtype != PROX_FDTYPE_SOCKET {
                    continue;
                }
                // SAFETY: `sock_buf` has exact `sizeof(struct socket_fdinfo)` (792 bytes).
                let r = unsafe {
                    proc_pidfdinfo(
                        pid,
                        fd,
                        PROC_PIDFDSOCKETINFO,
                        sock_buf.as_mut_ptr().cast::<c_void>(),
                        SIZEOF_SOCKET_FDINFO as libc::c_int,
                    )
                };
                if r < SIZEOF_SOCKET_FDINFO as libc::c_int {
                    continue;
                }
                let soi_kind = i32::from_ne_bytes([
                    sock_buf[OFF_SOI_KIND],
                    sock_buf[OFF_SOI_KIND + 1],
                    sock_buf[OFF_SOI_KIND + 2],
                    sock_buf[OFF_SOI_KIND + 3],
                ]);
                if soi_kind != SOCKINFO_TCP {
                    continue;
                }
                let tcpsi_state = i32::from_ne_bytes([
                    sock_buf[OFF_TCPSI_STATE],
                    sock_buf[OFF_TCPSI_STATE + 1],
                    sock_buf[OFF_TCPSI_STATE + 2],
                    sock_buf[OFF_TCPSI_STATE + 3],
                ]);
                if tcpsi_state != TSI_S_LISTEN {
                    continue;
                }
                let port = u16::from_be_bytes([sock_buf[OFF_INSI_LPORT], sock_buf[OFF_INSI_LPORT + 1]]);
                if !target_ports.contains(&port) {
                    continue;
                }
                let vflag = sock_buf[OFF_INSI_VFLAG];
                if (vflag & INI_IPV4) != 0 {
                    let a = &sock_buf[OFF_INSI_LADDR_V4..OFF_INSI_LADDR_V4 + 4];
                    let is_wild = a == [0, 0, 0, 0];
                    let is_loop = a[0] == 127;
                    out.push(TcpListenerEntry {
                        pid,
                        port,
                        is_wildcard: is_wild,
                        is_loopback: is_loop,
                        addr_label: format!("{}.{}.{}.{}:{port}", a[0], a[1], a[2], a[3]),
                    });
                } else if (vflag & INI_IPV6) != 0 {
                    let a = &sock_buf[OFF_INSI_LADDR_V6..OFF_INSI_LADDR_V6 + 16];
                    let is_wild = a == [0u8; 16];
                    let is_v6_loop = a == [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
                    let is_v4_mapped_loop = a[..12] == [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff] && a[12] == 127;
                    out.push(TcpListenerEntry {
                        pid,
                        port,
                        is_wildcard: is_wild,
                        is_loopback: is_v6_loop || is_v4_mapped_loop,
                        addr_label: if is_wild {
                            format!("[::]:{port}")
                        } else if is_v6_loop {
                            format!("[::1]:{port}")
                        } else {
                            format!("[ipv6]:{port}")
                        },
                    });
                }
            }
        }
    }

    struct FdList(Vec<libc::c_int>);
    impl Drop for FdList {
        fn drop(&mut self) {
            for &fd in &self.0 {
                // SAFETY: each stored descriptor is valid and owned exclusively by `FdList`.
                unsafe { libc::close(fd) };
            }
        }
    }

    fn push_unique_v4(
        addrs: &mut Vec<(libc::sockaddr_storage, libc::socklen_t)>,
        seen_v4: &mut Vec<[u8; 4]>,
        ip: [u8; 4],
    ) {
        if addrs.len() >= 32 || seen_v4.contains(&ip) {
            return;
        }
        seen_v4.push(ip);
        // SAFETY: `sockaddr_storage` and `sockaddr_in` are C POD structs valid when zero-initialized.
        let mut ss: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
        let sin_len = std::mem::size_of::<libc::sockaddr_in>();
        // SAFETY: `ss` is suitably aligned and larger than `sockaddr_in`.
        let sin = unsafe { &mut *(&mut ss as *mut libc::sockaddr_storage).cast::<libc::sockaddr_in>() };
        sin.sin_len = sin_len as u8;
        sin.sin_family = libc::AF_INET as libc::sa_family_t;
        sin.sin_addr = libc::in_addr {
            s_addr: u32::from_ne_bytes(ip),
        };
        addrs.push((ss, sin_len as libc::socklen_t));
    }

    fn push_unique_v6(
        addrs: &mut Vec<(libc::sockaddr_storage, libc::socklen_t)>,
        seen_v6: &mut Vec<[u8; 16]>,
        ip: [u8; 16],
    ) {
        if addrs.len() >= 32 || seen_v6.contains(&ip) {
            return;
        }
        seen_v6.push(ip);
        // SAFETY: `sockaddr_storage` and `sockaddr_in6` are C POD structs valid when zero-initialized.
        let mut ss: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
        let sin6_len = std::mem::size_of::<libc::sockaddr_in6>();
        // SAFETY: `ss` is suitably aligned and larger than `sockaddr_in6`.
        let sin6 =
            unsafe { &mut *(&mut ss as *mut libc::sockaddr_storage).cast::<libc::sockaddr_in6>() };
        sin6.sin6_len = sin6_len as u8;
        sin6.sin6_family = libc::AF_INET6 as libc::sa_family_t;
        sin6.sin6_addr.s6_addr = ip;
        addrs.push((ss, sin6_len as libc::socklen_t));
    }

    /// Fail-safe kernel TCP `ECONNREFUSED` pre-check across loopback (`127.0.0.1`, `::1`) and
    /// host interface addresses before falling back to full `libproc` FD scanning.
    pub fn all_ports_definitely_idle(ports: &[u16]) -> bool {
        if ports.is_empty() {
            return true;
        }
        let mut addrs: Vec<(libc::sockaddr_storage, libc::socklen_t)> = Vec::with_capacity(16);
        let mut seen_v4: Vec<[u8; 4]> = Vec::with_capacity(8);
        let mut seen_v6: Vec<[u8; 16]> = Vec::with_capacity(8);
        push_unique_v4(&mut addrs, &mut seen_v4, [127, 0, 0, 1]);
        push_unique_v6(
            &mut addrs,
            &mut seen_v6,
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
        );

        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: `getifaddrs` allocates a linked list freed unconditionally below via `freeifaddrs`.
        if unsafe { libc::getifaddrs(&mut ifap) } != 0 || ifap.is_null() {
            return false;
        }
        let mut cur = ifap;
        while !cur.is_null() && addrs.len() < 32 {
            // SAFETY: `cur` is non-null inside the `getifaddrs` list.
            let ifa = unsafe { &*cur };
            if !ifa.ifa_addr.is_null()
                && (ifa.ifa_flags & (libc::IFF_UP as u32)) != 0
                && (ifa.ifa_flags & (libc::IFF_POINTOPOINT as u32)) == 0
            {
                // SAFETY: `ifa_addr` is non-null and holds a valid `sa_family`.
                let fam = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
                if fam == libc::AF_INET {
                    // SAFETY: `sa_family == AF_INET` guarantees `sockaddr_in`.
                    let sin = unsafe { &*(ifa.ifa_addr.cast::<libc::sockaddr_in>()) };
                    push_unique_v4(&mut addrs, &mut seen_v4, sin.sin_addr.s_addr.to_ne_bytes());
                } else if fam == libc::AF_INET6 {
                    // SAFETY: `sa_family == AF_INET6` guarantees `sockaddr_in6`.
                    let sin6 = unsafe { &*(ifa.ifa_addr.cast::<libc::sockaddr_in6>()) };
                    let b = sin6.sin6_addr.s6_addr;
                    let is_link_local = b[0] == 0xfe && (b[1] & 0xc0) == 0x80;
                    if !is_link_local {
                        push_unique_v6(&mut addrs, &mut seen_v6, b);
                    }
                }
            }
            cur = ifa.ifa_next;
        }
        // SAFETY: `ifap` was returned non-null by `getifaddrs`.
        unsafe { libc::freeifaddrs(ifap) };

        let mut owned_fds = FdList(Vec::with_capacity(addrs.len() * ports.len()));
        let mut pending: Vec<libc::pollfd> = Vec::with_capacity(addrs.len() * ports.len());

        for &(base_ss, slen) in &addrs {
            for &port in ports {
                let mut ss = base_ss;
                let fam = i32::from(ss.ss_family);
                if fam == libc::AF_INET {
                    // SAFETY: `ss_family == AF_INET`.
                    let sin = unsafe {
                        &mut *(&mut ss as *mut libc::sockaddr_storage).cast::<libc::sockaddr_in>()
                    };
                    sin.sin_port = port.to_be();
                } else {
                    // SAFETY: `ss_family == AF_INET6`.
                    let sin6 = unsafe {
                        &mut *(&mut ss as *mut libc::sockaddr_storage).cast::<libc::sockaddr_in6>()
                    };
                    sin6.sin6_port = port.to_be();
                }
                // SAFETY: valid address family, stream socket, protocol 0.
                let s = unsafe { libc::socket(fam, libc::SOCK_STREAM, 0) };
                if s < 0 {
                    return false;
                }
                // SAFETY: `s` is an open socket fd; setting `O_NONBLOCK`.
                if unsafe { libc::fcntl(s, libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
                    unsafe { libc::close(s) };
                    return false;
                }
                // SAFETY: `s` is valid and `ss` has valid `slen`.
                let rc = unsafe {
                    libc::connect(
                        s,
                        (&ss as *const libc::sockaddr_storage).cast::<libc::sockaddr>(),
                        slen,
                    )
                };
                if rc == 0 {
                    // Listener accepted immediately -> not idle.
                    unsafe { libc::close(s) };
                    return false;
                }
                match std::io::Error::last_os_error().raw_os_error() {
                    Some(e) if e == libc::ECONNREFUSED => {
                        unsafe { libc::close(s) };
                    }
                    Some(e) if e == libc::EINPROGRESS => {
                        owned_fds.0.push(s);
                        pending.push(libc::pollfd {
                            fd: s,
                            events: libc::POLLOUT,
                            revents: 0,
                        });
                    }
                    _ => {
                        unsafe { libc::close(s) };
                        return false;
                    }
                }
            }
        }

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(5);
        while !pending.is_empty() {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                return false;
            }
            let rem_ms = (rem.as_millis().max(1)) as libc::c_int;
            // SAFETY: `pending` points to `pending.len()` valid `pollfd` structs.
            let pr =
                unsafe { libc::poll(pending.as_mut_ptr(), pending.len() as libc::nfds_t, rem_ms) };
            if pr <= 0 {
                return false;
            }
            let mut idx = 0;
            while idx < pending.len() {
                let pfd = pending[idx];
                if pfd.revents == 0 {
                    idx += 1;
                    continue;
                }
                let mut so_err: libc::c_int = 0;
                let mut elen = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
                // SAFETY: `pfd.fd` is an open socket fd and `so_err`/`elen` are valid.
                let gsrc = unsafe {
                    libc::getsockopt(
                        pfd.fd,
                        libc::SOL_SOCKET,
                        libc::SO_ERROR,
                        (&mut so_err as *mut libc::c_int).cast::<libc::c_void>(),
                        &mut elen,
                    )
                };
                if gsrc != 0 || so_err != libc::ECONNREFUSED {
                    return false;
                }
                pending.swap_remove(idx);
            }
        }
        true
    }
}

/// Inspect active TCP listeners for `ports` without spawning `lsof` (native `libproc` on macOS).
pub fn inspect_tcp_listeners(ports: &[u16]) -> Vec<TcpListenerEntry> {
    #[cfg(target_os = "macos")]
    {
        mac_libproc::inspect_tcp_listeners(ports)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = ports;
        Vec::new()
    }
}

#[cfg(target_os = "macos")]
fn try_cockpit_sockets_cached() -> Option<(bool, String, String)> {
    let cache = SOCKET_CACHE.get()?;
    let pcb_now = mac_libproc::read_tcp_pcbcount();
    let guard = cache.read().ok()?;
    let hit = guard.as_ref()?;
    if hit.pcb_count.is_some()
        && hit.pcb_count == pcb_now
        && hit.checked_at.elapsed() < Duration::from_secs(2)
    {
        Some((hit.ports_ok, hit.summary.clone(), hit.detail.clone()))
    } else {
        None
    }
}

#[cfg(not(target_os = "macos"))]
fn try_cockpit_sockets_cached() -> Option<(bool, String, String)> {
    None
}

#[cfg(target_os = "macos")]
fn check_cockpit_loopback_sockets() -> (bool, String, String) {
    let pcb_now = mac_libproc::read_tcp_pcbcount();
    let cache = SOCKET_CACHE.get_or_init(|| RwLock::new(None));
    if let Ok(guard) = cache.read()
        && let Some(hit) = guard.as_ref()
        && hit.pcb_count.is_some()
        && hit.pcb_count == pcb_now
        && hit.checked_at.elapsed() < Duration::from_secs(2)
    {
        return (hit.ports_ok, hit.summary.clone(), hit.detail.clone());
    }

    if mac_libproc::all_ports_definitely_idle(&[4010, 4011, 4012]) {
        // Sample `pcbcount` AFTER closing probe client sockets so warm cache checks match XNU's table.
        let pcb_after = mac_libproc::read_tcp_pcbcount();
        let res = (
            true,
            "Ports 4010/4011/4012 idle (loopback clean)".to_string(),
            "No wildcard listeners on cockpit control ports.".to_string(),
        );
        if let Ok(mut guard) = cache.write() {
            *guard = Some(CachedSocketCheck {
                pcb_count: pcb_after,
                checked_at: Instant::now(),
                ports_ok: res.0,
                summary: res.1.clone(),
                detail: res.2.clone(),
            });
        }
        return res;
    }

    let entries = mac_libproc::inspect_tcp_listeners(&[4010, 4011, 4012]);
    let mut wildcard = Vec::new();
    let mut loopback = Vec::new();
    for e in entries {
        if e.is_wildcard || !e.is_loopback {
            wildcard.push(format!("pid={} {}", e.pid, e.addr_label));
        } else {
            loopback.push(format!("pid={} {}", e.pid, e.addr_label));
        }
    }

    let res = if !wildcard.is_empty() {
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
    };

    if let Ok(mut guard) = cache.write() {
        *guard = Some(CachedSocketCheck {
            pcb_count: pcb_now,
            checked_at: Instant::now(),
            ports_ok: res.0,
            summary: res.1.clone(),
            detail: res.2.clone(),
        });
    }
    res
}

#[cfg(not(target_os = "macos"))]
fn check_cockpit_loopback_sockets() -> (bool, String, String) {
    let out = Command::new("lsof")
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

/// Who wrote a gate result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GateEvidenceSource {
    DaemonInternal,
    CalibrationExecutor,
    /// A result from before evidence was partitioned, or from an unverified caller.
    LegacyUntrusted,
}

/// The partition that one gate result belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateEvidenceMetadata {
    pub verified_subject_id: Option<String>,
    pub hardware_key: Option<String>,
    pub image_version: Option<String>,
    pub policy_rev: u32,
    pub expires_wall_s: Option<i64>,
    pub evidence_hash: String,
    pub source: GateEvidenceSource,
}

/// True if a gate result still counts for this subject, hardware, image and policy revision.
///
/// G1 and G11 are bound to a hardware key and G4 to an image version. An unknown gate ID is
/// refused, so that a misspelled ID cannot skip those bindings.
#[allow(clippy::too_many_arguments)]
pub fn is_evidence_current(
    gate_id: &str,
    status: GateStatus,
    meta: &GateEvidenceMetadata,
    expected_subject: &str,
    expected_hardware_key: Option<&str>,
    expected_image_version: Option<&str>,
    current_policy_rev: u32,
    now_wall_s: i64,
) -> bool {
    let bound = |recorded: &Option<String>, expected: Option<&str>| {
        expected.is_some_and(|e| !e.is_empty() && recorded.as_deref() == Some(e))
    };
    let partition_matches = match gate_id {
        "G1" | "G11" => bound(&meta.hardware_key, expected_hardware_key),
        "G4" => bound(&meta.image_version, expected_image_version),
        "G2" | "G3" | "G5" | "G6" | "G7" | "G8" | "G9" | "G10" | "G12" => true,
        _ => false,
    };
    partition_matches
        && status == GateStatus::Pass
        && meta.source != GateEvidenceSource::LegacyUntrusted
        && bound(&meta.verified_subject_id, Some(expected_subject))
        && meta.policy_rev == current_policy_rev
        && !meta.expires_wall_s.is_some_and(|exp| now_wall_s >= exp)
        && !meta.evidence_hash.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const NOW: i64 = 1_796_000_000;
    const L4: &str = "VARIANT_GPU/L4/SHAPE_STANDARD";
    const IMAGE: &str = "image-7";

    fn evidence() -> GateEvidenceMetadata {
        GateEvidenceMetadata {
            verified_subject_id: Some("alice".into()),
            hardware_key: Some(L4.into()),
            image_version: Some(IMAGE.into()),
            policy_rev: 2,
            expires_wall_s: Some(NOW + 60),
            evidence_hash: "hash".into(),
            source: GateEvidenceSource::DaemonInternal,
        }
    }

    fn current(gate_id: &str, meta: &GateEvidenceMetadata) -> bool {
        is_evidence_current(
            gate_id,
            GateStatus::Pass,
            meta,
            "alice",
            Some(L4),
            Some(IMAGE),
            2,
            NOW,
        )
    }

    fn changed(mutate: impl FnOnce(&mut GateEvidenceMetadata)) -> GateEvidenceMetadata {
        let mut meta = evidence();
        mutate(&mut meta);
        meta
    }

    #[test]
    fn evidence_counts_for_its_own_partition() {
        for gate in [
            "G1", "G2", "G3", "G4", "G5", "G6", "G7", "G8", "G9", "G10", "G11", "G12",
        ] {
            assert!(current(gate, &evidence()), "{gate}");
        }
        let calibrated = changed(|m| m.source = GateEvidenceSource::CalibrationExecutor);
        assert!(current("G11", &calibrated));
        assert!(current("G1", &changed(|m| m.expires_wall_s = None)));
    }

    #[test]
    fn evidence_from_another_partition_is_refused() {
        for meta in [
            changed(|m| m.verified_subject_id = None),
            changed(|m| m.verified_subject_id = Some("bob".into())),
            changed(|m| m.policy_rev = 1),
            changed(|m| m.policy_rev = 3),
            changed(|m| m.expires_wall_s = Some(NOW)),
            changed(|m| m.expires_wall_s = Some(NOW - 1)),
            changed(|m| m.evidence_hash = String::new()),
            changed(|m| m.source = GateEvidenceSource::LegacyUntrusted),
        ] {
            assert!(!current("G2", &meta), "{meta:?}");
        }
        for status in [GateStatus::Fail, GateStatus::Stale, GateStatus::Pending] {
            assert!(!is_evidence_current(
                "G2",
                status,
                &evidence(),
                "alice",
                None,
                None,
                2,
                NOW
            ));
        }
        let anonymous = changed(|m| m.verified_subject_id = Some(String::new()));
        assert!(!is_evidence_current(
            "G2",
            GateStatus::Pass,
            &anonymous,
            "",
            None,
            None,
            2,
            NOW
        ));
        for unknown in ["", "G0", "G13", "g11", "G11 "] {
            assert!(!current(unknown, &evidence()), "{unknown:?}");
        }
    }

    #[test]
    fn hardware_and_image_bindings_are_required() {
        let other_hardware =
            changed(|m| m.hardware_key = Some("VARIANT_TPU/V5E1/SHAPE_STANDARD".into()));
        let no_hardware = changed(|m| m.hardware_key = None);
        for gate in ["G1", "G11"] {
            assert!(!current(gate, &other_hardware));
            assert!(!current(gate, &no_hardware));
            assert!(!is_evidence_current(
                gate,
                GateStatus::Pass,
                &no_hardware,
                "alice",
                None,
                Some(IMAGE),
                2,
                NOW
            ));
        }
        let other_image = changed(|m| m.image_version = Some("image-8".into()));
        let no_image = changed(|m| m.image_version = None);
        assert!(!current("G4", &other_image));
        assert!(!current("G4", &no_image));
        assert!(!is_evidence_current(
            "G4",
            GateStatus::Pass,
            &no_image,
            "alice",
            Some(L4),
            None,
            2,
            NOW
        ));
        assert!(current("G9", &no_image));
    }

    #[test]
    fn libproc_detects_loopback_and_wildcard_tcp_listeners() {
        let loop_sock = TcpListener::bind("127.0.0.1:0").unwrap();
        let loop_port = loop_sock.local_addr().unwrap().port();
        let wild_sock = TcpListener::bind("0.0.0.0:0").unwrap();
        let wild_port = wild_sock.local_addr().unwrap().port();

        let entries = inspect_tcp_listeners(&[loop_port, wild_port]);
        let found_loop = entries.iter().find(|e| e.port == loop_port).unwrap();
        assert!(found_loop.is_loopback);
        assert!(!found_loop.is_wildcard);

        let found_wild = entries.iter().find(|e| e.port == wild_port).unwrap();
        assert!(found_wild.is_wildcard);
        assert!(!found_wild.is_loopback);
    }

    #[test]
    fn stat_inode_cache_invalidates_when_binary_changes() {
        let dir = std::env::temp_dir().join(format!("ultra-gate-bin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("fakebin");
        std::fs::write(&bin, "#!/bin/sh\necho 'v1'\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let fp1 = fingerprint_file(&bin).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&bin, "#!/bin/sh\necho 'v2-longer'\n").unwrap();
        let fp2 = fingerprint_file(&bin).unwrap();
        assert_ne!(fp1, fp2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_hung_version_check_is_killed_and_reaped_at_its_deadline() {
        let pid_file = std::env::temp_dir().join(format!("ultra-gate-hung-{}", std::process::id()));
        let _ = std::fs::remove_file(&pid_file);
        let started = Instant::now();
        // `exec` keeps the process ID, so the file names the process that must be ended.
        let answer = check_binary_version_uncached(
            "hung",
            Path::new("/bin/sh"),
            &[
                "-c",
                "echo $$ > \"$0\"; exec /bin/sleep 30",
                pid_file.to_str().unwrap(),
            ],
            Duration::from_secs(1),
        );
        assert_eq!(answer, None);
        assert!(started.elapsed() < Duration::from_secs(10));
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // A process that is not reaped still takes a signal, so this shows the reap.
        // SAFETY: signal 0 sends nothing.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
        let _ = std::fs::remove_file(&pid_file);
    }

    #[test]
    fn a_grandchild_that_keeps_the_pipe_does_not_hold_the_version_check() {
        let started = Instant::now();
        let answer = check_binary_version_uncached(
            "wrapper",
            Path::new("/bin/sh"),
            &["-c", "/bin/sleep 8 & echo v1"],
            Duration::from_secs(30),
        );
        assert_eq!(answer, Some((true, "v1".to_string())));
        assert!(started.elapsed() < Duration::from_secs(6));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn fast_idle_probe_detects_active_listeners_and_idle_ports() {
        let loop_sock = TcpListener::bind("127.0.0.1:0").unwrap();
        let loop_port = loop_sock.local_addr().unwrap().port();
        let wild_sock = TcpListener::bind("0.0.0.0:0").unwrap();
        let wild_port = wild_sock.local_addr().unwrap().port();
        let closed_sock = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = closed_sock.local_addr().unwrap().port();
        drop(closed_sock);

        assert!(!mac_libproc::all_ports_definitely_idle(&[loop_port]));
        assert!(!mac_libproc::all_ports_definitely_idle(&[wild_port]));
        assert!(mac_libproc::all_ports_definitely_idle(&[closed_port]));
    }
}
