//! `ultra` — High-performance Rust CLI for Google AI Ultra 5x.
//!
//! Architecture:
//! - Fast `<2 ms` startup: links ZERO HTTP server (`axum`/`hyper`) dependencies.
//! - Mutations flow strictly to `ultra-daemon` over private Unix-domain socket IPC (`0700` dir)
//!   with signed IPC v4. Manual balance entry is retired in Release 2.0.
//! - The CLI sends no human-gated request: that needs the menu bar app and Touch ID.
//! - Explicit `--offline-ro` diagnostic mode reads `cockpit.db` strictly in `SQLITE_OPEN_READ_ONLY`.
//! - `ultra demo` runs the verified offline acceptance proof (rejected unsafe leases + recovered
//!   interrupted shutdown across a simulated macOS sleep gap).

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand, ValueEnum};
use ultra_contract::{
    AccountProfileView, CockpitSnapshot, GateStatus, IPC_MAGIC, MAX_IPC_FRAME_BYTES,
    PROTOCOL_VERSION_V4, PublicIpcEnvelope, PublicIpcPayload, PublicIpcRequest, PublicIpcResponse,
    RuntimeLeaseRequest, decode_postcard_payload, encode_postcard_frame,
    shm::{StatusShmCopy, StatusShmReader},
};
use ultra_domain::{
    Accelerator, AdmissionPolicy, BenchReceipt, LeaseState, MicroUsd, MilliCu, Seconds,
    SleepPolicy, WorkloadProfile, verified_rev21_plan,
};
use ultra_engine::{ClockSample, CockpitEngine, SleepDetection};
use ultra_gates::{run_host_doctor, synthetic_doctor_report};
use ultra_store::{LedgerReader, LedgerWriter, OpenMode};
use uuid::Uuid;

// The daemon's lock source, so that both writers obey one lock protocol. This crate does not
// depend on `ultra-control`, which would add its HTTP stack to this binary.
#[path = "../../ultra-control/src/lock.rs"]
mod lock;
mod tui;

/// `codesign` takes the signing identifier of a program from this section. The daemon permits
/// only `local.ultra-cockpit.cli`, and without the section the identifier is the file name.
#[cfg(target_os = "macos")]
mod info_plist {
    const TEXT: &str = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<plist version="1.0"><dict>"#,
        "<key>CFBundleIdentifier</key><string>local.ultra-cockpit.cli</string>",
        "<key>CFBundleName</key><string>ultra</string>",
        "</dict></plist>"
    );

    #[used]
    // SAFETY: the linker only copies these bytes into a section that no code reads or runs.
    #[unsafe(link_section = "__TEXT,__info_plist")]
    static SECTION: [u8; TEXT.len()] = {
        let mut bytes = [0u8; TEXT.len()];
        bytes.copy_from_slice(TEXT.as_bytes());
        bytes
    };
}

const APPROVAL_IN_APP: &str = "This command needs your approval in the Ultra Cockpit menu bar app \
(local.ultra-cockpit.menubar) with Touch ID or your login password. The ultra CLI cannot approve \
it. Nothing was sent to the daemon.";

#[derive(Parser)]
#[command(
    name = "ultra",
    version,
    about = "Google AI Ultra 5x Safe Engine CLI"
)]
struct Cli {
    /// Override daemon Unix-domain socket path (default ~/.local/share/ultra-cockpit/daemon.sock).
    #[arg(long, global = true)]
    socket: Option<PathBuf>,

    /// Override SQLite ledger path for `init` or explicit `--offline-ro` diagnostics.
    #[arg(long, global = true)]
    db: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run read-only host audit (5 macOS credential dirs, loopback sockets, litellm-platform, agy).
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Initialize `cockpit.db` outside Git worktrees using verified checksummed STRICT migrations.
    Init,
    /// Show operational admission status, active lanes, and reserves (IPC, --fast mmap shm, or --offline-ro).
    Status {
        #[arg(long)]
        offline_ro: bool,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        fast: bool,
    },
    /// Show the read-only terminal dashboard. Enter q and press Return to exit.
    Tui {
        /// Print one snapshot without terminal control codes.
        #[arg(long)]
        once: bool,
        /// Use an in-memory example. Do not contact the daemon.
        #[arg(long)]
        demo: bool,
    },
    /// Show the reconciled twelve-owner monthly budget and verify exact conservation math.
    Budget,
    /// Show live verification gate status (G1–G12).
    Gates {
        #[arg(long)]
        offline_ro: bool,
    },
    /// Stop the runtimes that you name. A stop needs no approval.
    Stop(StopArgs),
    /// The same as `stop`.
    Kill(StopArgs),
    /// Close local connections to a runtime. The runtime keeps running.
    Disconnect {
        #[arg(long)]
        lease_id: String,
        /// Close only this connection.
        #[arg(long)]
        connection_id: Option<String>,
    },
    /// Request a runtime from `ultra-daemon`.
    Runtime {
        #[command(subcommand)]
        action: RuntimeAction,
    },
    /// Run one clock reconcile step in `ultra-daemon`.
    Reconcile,
    /// Read the Colab accounts again.
    RefreshColab {
        /// Target account alias, short code, or profile ID (default: all accounts).
        #[arg(long)]
        account: Option<String>,
    },
    /// The same as `account set-agy`.
    SetActiveAgy {
        /// Account alias, short code, or profile ID.
        account: String,
    },
    /// Needs the menu bar app and Touch ID.
    #[command(aliases = ["approve-runtime", "approve-calibration"])]
    Approve(Ignored),
    /// Needs the menu bar app and Touch ID.
    StartCalibration(Ignored),
    /// Needs the menu bar app and Touch ID.
    ClearReconciliation(Ignored),
    /// Needs the menu bar app and Touch ID.
    ConfirmAmbiguousAbsent(Ignored),
    /// Needs the menu bar app and Touch ID.
    ClearUnresolvedHold(Ignored),
    /// Trigger an immediate live telemetry sync inside `ultra-daemon` and print updated status.
    Sync {
        #[arg(long)]
        json: bool,
    },
    /// Run real read-only local verification probes (G9/G10/G12 + Mac doctor) via `ultra-daemon`.
    Probe {
        #[arg(long)]
        json: bool,
    },
    /// Run real automated safety gate verifiers (G10, G8, G5, G6, G7) via `ultra-daemon`.
    VerifyGates {
        /// Account alias, short code, or profile ID (defaults to `per`).
        #[arg(long)]
        account: Option<String>,
        /// Comma-separated gate IDs to verify (defaults to G10,G8,G5,G6,G7).
        #[arg(long, value_delimiter = ',')]
        gates: Vec<String>,
    },
    /// Retired in Release 2.0 (admission uses direct colab_checks).
    #[command(hide = true)]
    RecordBalance(Ignored),
    /// Record Flow Video/Music credit consumption in `cockpit.db` via `ultra-daemon`.
    RecordFlow {
        #[arg(long)]
        owner: String,
        #[arg(long, default_value_t = 0)]
        video: i64,
        #[arg(long, default_value_t = 0)]
        music: i64,
        #[arg(long, default_value = "CLI usage record")]
        note: String,
    },
    /// Record settled GCP spend against an owner project via `ultra-daemon`.
    RecordGcp {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        route: String,
        #[arg(long)]
        usd: f64,
        #[arg(long, default_value = "my-ai-searcher-1681174227601")]
        project_id: String,
        /// Target account alias, short code, or profile ID (default: per).
        #[arg(long)]
        account: Option<String>,
    },
    /// Manage multiple Google AI Ultra accounts (Personal / PER, LSC / LSC, etc.).
    Account {
        #[command(subcommand)]
        action: AccountAction,
    },
    /// Manage Phase 1 Standard GCE builder VMs via `ultra-daemon`.
    Gce {
        #[command(subcommand)]
        action: GceAction,
    },
    /// Run the offline acceptance proof: rejected unsafe leases + interrupted shutdown recovery.
    Demo,
}

#[derive(Subcommand)]
enum GceAction {
    /// Show GCE builder VM leases and pending approvals from `ultra-daemon`.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Needs the menu bar app and Touch ID.
    Approve(Ignored),
    /// Submit an approved GCE build spec JSON file (requires an approval ID from the menu bar app).
    Request {
        #[arg(long)]
        spec_json: PathBuf,
        #[arg(long)]
        approval_id: String,
        #[arg(long)]
        build_id: String,
        #[arg(long, default_value_t = 3_600)]
        ttl: u64,
        #[arg(long)]
        tail: Option<u64>,
    },
    /// Emergency-stop one or more GCE builder VMs (no Touch ID needed).
    Stop {
        #[arg(long = "lease-id", required = true)]
        lease_ids: Vec<String>,
        #[arg(long, default_value = "CLI GCE stop")]
        reason: String,
    },
}

/// Arguments of a command that the CLI cannot run. They are accepted, so that the person gets
/// the reason and not a parse error.
#[derive(clap::Args)]
struct Ignored {
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
    _rest: Vec<String>,
}

#[derive(clap::Args)]
struct StopArgs {
    /// Lease to stop. Repeat the flag to stop more leases.
    #[arg(
        long = "lease-id",
        required_unless_present = "all",
        conflicts_with = "all"
    )]
    lease_ids: Vec<String>,
    /// Stop all runtimes. Name each lease that you confirm with --confirm-ids.
    #[arg(long, requires = "confirm_ids")]
    all: bool,
    /// Lease IDs from `ultra status` and `ultra gce status`, separated by commas.
    #[arg(long, value_delimiter = ',', requires = "all")]
    confirm_ids: Vec<String>,
    #[arg(long, default_value = "CLI operator stop")]
    reason: String,
}

impl StopArgs {
    /// The request holds only IDs that the person typed.
    fn into_request(self) -> Result<PublicIpcRequest, String> {
        let Self {
            lease_ids,
            all,
            confirm_ids,
            reason,
        } = self;
        let ids = if all { &confirm_ids } else { &lease_ids };
        if ids.is_empty() || ids.iter().any(|id| id.trim().is_empty()) {
            return Err("A lease ID is empty. Copy IDs from `ultra status` and `ultra gce status`.".into());
        }
        Ok(if all {
            PublicIpcRequest::StopAllConfirmed {
                expected_lease_ids: confirm_ids,
                reason,
            }
        } else {
            PublicIpcRequest::StopSelected { lease_ids, reason }
        })
    }
}

#[derive(Subcommand)]
enum RuntimeAction {
    /// Request one runtime. A production runtime needs an approval ID from the menu bar app.
    Request(Box<RuntimeRequestArgs>),
}

#[derive(clap::Args)]
struct RuntimeRequestArgs {
    /// Account profile ID.
    #[arg(long)]
    profile: String,
    #[arg(long)]
    owner: String,
    /// Exact provider text, such as VARIANT_GPU/L4/SHAPE_STANDARD.
    #[arg(long)]
    hardware_key: String,
    #[arg(long)]
    workload: WorkloadArg,
    #[arg(long, default_value = "stop-on-sleep")]
    sleep_policy: SleepPolicyArg,
    /// Time to live, in seconds.
    #[arg(long)]
    ttl: u64,
    /// Teardown time after the deadline, in seconds.
    #[arg(long)]
    tail: Option<u64>,
    #[arg(long)]
    job_label: String,
    #[arg(long)]
    approval_id: Option<String>,
}

/// Each workload that `RequestRuntime` accepts. A calibration starts in the menu bar app.
#[derive(Clone, Copy, ValueEnum)]
enum WorkloadArg {
    AccountMonitor,
    InteractiveCompute,
    SupervisedExecution,
    UnattendedExecution,
    ExternalStorage,
    AgentExecution,
}

impl From<WorkloadArg> for WorkloadProfile {
    fn from(value: WorkloadArg) -> Self {
        match value {
            WorkloadArg::AccountMonitor => Self::AccountMonitor,
            WorkloadArg::InteractiveCompute => Self::InteractiveCompute,
            WorkloadArg::SupervisedExecution => Self::SupervisedExecution,
            WorkloadArg::UnattendedExecution => Self::UnattendedExecution,
            WorkloadArg::ExternalStorage => Self::ExternalStorage,
            WorkloadArg::AgentExecution => Self::AgentExecution,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum SleepPolicyArg {
    StopOnSleep,
    KeepRunning,
}

impl From<SleepPolicyArg> for SleepPolicy {
    fn from(value: SleepPolicyArg) -> Self {
        match value {
            SleepPolicyArg::StopOnSleep => Self::StopOnSleep,
            SleepPolicyArg::KeepRunning => Self::KeepRunning,
        }
    }
}

#[derive(Subcommand)]
enum AccountAction {
    /// List configured Google AI Ultra subscription accounts and their status.
    List {
        #[arg(long)]
        offline_ro: bool,
        #[arg(long)]
        json: bool,
    },
    /// Add or update an account profile. Needs the menu bar app and Touch ID.
    Add(Ignored),
    /// Sign into a specific account's isolated macOS Keychain slot without touching other accounts.
    Auth {
        /// Account alias, short code, or profile ID (e.g. LSC, Personal, lsc, per).
        account: String,
    },
    /// Tag which account owns live `agy usage --json` polling (preserves inactive snapshot).
    SetAgy {
        /// Account alias, short code, or profile ID (e.g. PER, LSC).
        account: String,
    },
}

fn default_state_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    home.join(".local/share/ultra-cockpit")
}

fn resolve_db(opt: Option<PathBuf>) -> PathBuf {
    opt.or_else(|| std::env::var_os("ULTRA_DB_PATH").map(PathBuf::from))
        .unwrap_or_else(|| default_state_dir().join("cockpit.db"))
}

fn resolve_sock(opt: Option<PathBuf>) -> PathBuf {
    opt.or_else(|| std::env::var_os("ULTRA_SOCKET_PATH").map(PathBuf::from))
        .unwrap_or_else(|| default_state_dir().join("daemon.sock"))
}

fn resolve_shm() -> PathBuf {
    std::env::var_os("ULTRA_SHM_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| default_state_dir().join("status.shm"))
}

fn now_wall_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// One response of the daemon. It answers a frame that it cannot read with a JSON line.
enum Reply {
    Postcard(Vec<u8>),
    Json(Vec<u8>),
}

fn read_ipc_frame(stream: &mut UnixStream) -> Result<Reply, String> {
    let mut first2 = [0u8; 2];
    stream
        .read_exact(&mut first2)
        .map_err(|e| format!("daemon IPC read error: {e}"))?;
    if first2 == IPC_MAGIC {
        let mut len_buf = [0u8; 4];
        stream.read_exact(&mut len_buf).map_err(|e| e.to_string())?;
        let len = u32::from_le_bytes(len_buf) as usize;
        if len == 0 || len > MAX_IPC_FRAME_BYTES {
            return Err(format!("binary IPC frame out of bounds: {len} bytes"));
        }
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload).map_err(|e| e.to_string())?;
        Ok(Reply::Postcard(payload))
    } else {
        let mut line = Vec::with_capacity(512);
        line.extend_from_slice(&first2);
        if !first2.contains(&b'\n') {
            let mut byte = [0u8; 1];
            loop {
                match stream.read(&mut byte) {
                    Ok(0) => break,
                    Ok(_) => {
                        if line.len() >= MAX_IPC_FRAME_BYTES {
                            return Err("JSON IPC response exceeds 1 MiB limit".into());
                        }
                        line.push(byte[0]);
                        if byte[0] == b'\n' {
                            break;
                        }
                    }
                    Err(e) => return Err(e.to_string()),
                }
            }
        }
        Ok(Reply::Json(line))
    }
}

/// Send one frame and read one response.
fn exchange(sock: &Path, frame: &[u8], timeout: Duration) -> Result<Reply, String> {
    let mut stream = UnixStream::connect(sock)
        .map_err(|e| format!("cannot connect to ultra-daemon at {}: {e}", sock.display()))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    stream.write_all(frame).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    read_ipc_frame(&mut stream)
}

const SHORT: Duration = Duration::from_secs(5);
/// For requests that wait for Google.
const PROVIDER: Duration = Duration::from_secs(30);

/// Send one IPC v4 request. The CLI never attaches a proof of approval.
fn send_v4(
    sock: &Path,
    request: PublicIpcRequest,
    timeout: Duration,
) -> Result<PublicIpcResponse, String> {
    let envelope = PublicIpcEnvelope {
        protocol_version: PROTOCOL_VERSION_V4,
        idempotency_key: format!("cli-{}", Uuid::new_v4()),
        caller: "ultra-cli".to_string(),
        human_auth: None,
        request,
    };
    let payload = match exchange(sock, &encode_postcard_frame(&envelope)?, timeout)? {
        Reply::Postcard(payload) => payload,
        Reply::Json(line) => {
            return Err(format!(
                "ultra-daemon refused the frame: {}",
                String::from_utf8_lossy(&line).trim()
            ));
        }
    };
    // The protocol version is the first field of a response.
    if payload.first().copied() != u8::try_from(PROTOCOL_VERSION_V4).ok() {
        return Err("ultra-daemon does not speak IPC v4. Install the matching release.".into());
    }
    decode_postcard_payload(&payload)
}

/// What the person can do about a refusal of the socket server.
fn refusal_hint(code: &str) -> Option<&'static str> {
    match code {
        "peer_not_trusted" => Some(
            "This `ultra` program is not a signed release. The daemon accepts signed requests \
             only from local.ultra-cockpit.cli of team G79P94VFF2.",
        ),
        "menubar_required" | "human_auth_required" => Some(APPROVAL_IN_APP),
        _ => None,
    }
}

/// Explain a refused request and end with status 1.
fn exit_refused(response: &PublicIpcResponse) -> ! {
    match &response.payload {
        PublicIpcPayload::Error { code, message } => {
            eprintln!("ultra: {code}: {message}");
            if let Some(hint) = refusal_hint(code) {
                eprintln!("{hint}");
            }
        }
        other => eprintln!("ultra: the daemon refused the request: {other:?}"),
    }
    std::process::exit(1);
}

/// Send a request and print its response. End with status 1 if the daemon refused it.
fn send_and_print(
    sock: &Path,
    request: PublicIpcRequest,
    timeout: Duration,
) -> Result<(), Box<dyn std::error::Error>> {
    let response = send_v4(sock, request, timeout)?;
    println!("{}", serde_json::to_string_pretty(&response)?);
    if !response.ok {
        exit_refused(&response);
    }
    Ok(())
}

/// Send a request that answers with a snapshot. End with status 1 on each other answer.
fn send_for_snapshot(
    sock: &Path,
    request: PublicIpcRequest,
    timeout: Duration,
) -> Result<CockpitSnapshot, String> {
    match send_v4(sock, request, timeout)? {
        PublicIpcResponse {
            ok: true,
            payload: PublicIpcPayload::Snapshot(snapshot),
            ..
        } => Ok(Arc::unwrap_or_clone(snapshot)),
        other => exit_refused(&other),
    }
}

fn set_active_agy(sock: &Path, db: &Path, account: &str) -> Result<(), Box<dyn std::error::Error>> {
    let profile = resolve_account_profile(sock, db, account)?;
    send_for_snapshot(
        sock,
        PublicIpcRequest::SetActiveAgyAccount {
            profile_id: profile.profile_id,
        },
        SHORT,
    )?;
    println!(
        "Active agy CLI account set to '{}' ({}). Inactive account's cached snapshot preserved.",
        profile.alias, profile.short_code
    );
    Ok(())
}

fn fetch_snapshot(sock: &Path, db: &Path, offline_ro: bool) -> Result<CockpitSnapshot, String> {
    if !offline_ro {
        match send_v4(sock, PublicIpcRequest::GetSnapshot, SHORT) {
            Ok(PublicIpcResponse {
                ok: true,
                payload: PublicIpcPayload::Snapshot(s),
                ..
            }) => return Ok(Arc::unwrap_or_clone(s)),
            Ok(resp) => return Err(format!("daemon rejected snapshot request: {resp:?}")),
            Err(e) => {
                return Err(format!(
                    "{e}\nHint: start `ultra-daemon`, or pass `--offline-ro` for read-only ledger diagnostics."
                ));
            }
        }
    }
    let reader = LedgerReader::new(db);
    let doctor = run_host_doctor();
    reader
        .read_snapshot(1, now_wall_s(), false, doctor)
        .map_err(|e| format!("offline read-only snapshot failed on {}: {e}", db.display()))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let db = resolve_db(cli.db);
    let sock = resolve_sock(cli.socket);

    match cli.command {
        Commands::Doctor { json } => {
            let report = run_host_doctor();
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "ultra doctor · {} · Mac loopback: {}",
                    if report.all_passed { "PASS" } else { "ATTN" },
                    if report.mac_loopback_ok {
                        "Loopback only"
                    } else {
                        "Wildcard bind found"
                    }
                );
                for c in &report.checks {
                    let badge = if c.ok { "PASS" } else { "FAIL" };
                    println!("  [{badge}] {:<12} {}", c.category, c.summary);
                    if !c.ok {
                        println!("         -> {}", c.detail);
                    }
                }
            }
            if !report.all_passed {
                std::process::exit(1);
            }
        }
        Commands::Init => {
            let _lock = lock::LedgerLock::acquire_for_db(&db)?;
            let w = LedgerWriter::open_file(&db, OpenMode::CreateOrOpen, now_wall_s())?;
            println!(
                "Initialized SQLite {} STRICT/WAL ledger at {} (schema v{}).",
                w.sqlite_version()?,
                db.display(),
                w.schema_version()
            );
        }
        Commands::Tui { once, demo } => tui::run(&sock, &db, once, demo)?,
        Commands::Status {
            offline_ro,
            json,
            fast,
        } => {
            if fast
                && !offline_ro
                && let Ok(reader) = StatusShmReader::open_ro(&resolve_shm())
                && let Some(copy) = reader.read_consistent()
                && copy.daemon_pid > 0
                && (0..=60).contains(&now_wall_s().saturating_sub(copy.captured_wall_s))
                && unsafe { libc::kill(copy.daemon_pid as libc::pid_t, 0) } == 0
            {
                if json {
                    let payload = serde_json::json!({
                        "source": "mmap-shm",
                        "daemon_pid": copy.daemon_pid,
                        "snapshot_seq": copy.snapshot_seq,
                        "captured_wall_s": copy.captured_wall_s,
                        "ledger_age_s": copy.ledger_age_s,
                        "admission_state": copy.admission_state,
                        "combined_rate_mcu_h": copy.combined_rate_mcu_h,
                        "max_combined_rate_mcu_h": copy.max_combined_rate_mcu_h,
                        "colab_balance_recorded": copy.colab_balance_recorded,
                        "colab_available_mcu": copy.colab_available_mcu,
                        "colab_floor_mcu": copy.colab_floor_mcu,
                        "gcp_spent_uusd": copy.gcp_spent_uusd,
                        "gcp_hourly_uusd": copy.gcp_hourly_uusd,
                        "colab_socket_evidence": copy.colab_socket_evidence,
                        "reconciliation_pending": copy.reconciliation_pending,
                        "active_lease_count": copy.active_lease_count,
                        "outbox_pending_count": copy.outbox_pending_count,
                    });
                    println!("{}", serde_json::to_string_pretty(&payload)?);
                } else {
                    print_shm_status_summary(&copy);
                }
            } else {
                let snap = fetch_snapshot(&sock, &db, offline_ro)?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&snap)?);
                } else {
                    print_status_summary(&snap);
                }
            }
        }
        Commands::Budget => {
            let plan = verified_rev21_plan();
            plan.verify_conservation()?;
            println!("{} — Conservation verified EXACT", plan.plan_name);
            println!(
                "{:<30} {:>8} {:>9} {:>10} {:>10}",
                "Owner", "Colab CU", "GCP USD", "Flow Vid", "Flow Mus"
            );
            for o in &plan.owners {
                println!(
                    "{:<30} {:>8} {:>9} {:>10} {:>10}",
                    o.owner_id,
                    o.colab_mcu.0 / 1_000,
                    o.gcp_uusd.format_usd(),
                    o.flow_video.0,
                    o.flow_music.0
                );
            }
            println!(
                "{:<30} {:>8} {:>9} {:>10} {:>10}",
                "Active ceiling",
                plan.colab_active_ceiling_mcu.0 / 1_000,
                plan.gcp_active_ceiling_uusd.format_usd(),
                plan.flow_video_active_ceiling.0,
                plan.flow_music_active_ceiling.0
            );
            println!(
                "{:<30} {:>8} {:>9} {:>10} {:>10}",
                "Hard Cliff / Reserve",
                plan.colab_hard_cliff_mcu.0 / 1_000,
                plan.gcp_breaker_reserve_uusd.format_usd(),
                plan.flow_video_reserve.0,
                plan.flow_music_reserve.0
            );
            println!(
                "{:<30} {:>8} {:>9} {:>10} {:>10}",
                "Total Monthly Grant",
                plan.colab_grant_mcu.0 / 1_000,
                plan.gcp_grant_uusd.format_usd(),
                plan.flow_video_grant.0,
                plan.flow_music_grant.0
            );
        }
        Commands::Gates { offline_ro } => {
            let snap = fetch_snapshot(&sock, &db, offline_ro)?;
            println!(
                "{:<6} {:<9} {:<38} {:>6}",
                "Gate", "Result", "Evidence", "Age"
            );
            for g in &snap.gates {
                println!(
                    "{:<6} {:<9} {:<38} {:>6}",
                    g.gate_id,
                    g.status.as_str(),
                    g.evidence_summary,
                    g.age_label
                );
            }
        }
        Commands::Stop(args) | Commands::Kill(args) => {
            send_and_print(&sock, args.into_request()?, SHORT)?;
        }
        Commands::Disconnect {
            lease_id,
            connection_id,
        } => {
            send_and_print(
                &sock,
                PublicIpcRequest::Disconnect {
                    lease_id,
                    connection_id,
                },
                SHORT,
            )?;
        }
        Commands::Runtime {
            action: RuntimeAction::Request(args),
        } => {
            let request = PublicIpcRequest::RequestRuntime(RuntimeLeaseRequest {
                profile_id: args.profile,
                owner_id: args.owner,
                hardware_key: args.hardware_key,
                workload: args.workload.into(),
                sleep_policy: args.sleep_policy.into(),
                ttl_s: Seconds(args.ttl),
                tail_s: args.tail.map(Seconds),
                job_label: args.job_label,
                approval_id: args.approval_id,
                replacing_lease_id: None,
            });
            send_and_print(&sock, request, PROVIDER)?;
        }
        Commands::Reconcile => {
            send_and_print(&sock, PublicIpcRequest::TriggerReconcile, SHORT)?;
        }
        Commands::RefreshColab { account } => {
            let request = match account {
                Some(ref raw) => PublicIpcRequest::RefreshColabAccount {
                    profile_id: resolve_account_id(&sock, &db, raw)?,
                },
                None => PublicIpcRequest::RefreshColab,
            };
            let snap = send_for_snapshot(&sock, request, PROVIDER)?;
            print_status_summary(&snap);
        }
        Commands::SetActiveAgy { account } => set_active_agy(&sock, &db, &account)?,
        Commands::Approve(_)
        | Commands::StartCalibration(_)
        | Commands::ClearReconciliation(_)
        | Commands::ConfirmAmbiguousAbsent(_)
        | Commands::ClearUnresolvedHold(_) => {
            eprintln!("ultra: {APPROVAL_IN_APP}");
            std::process::exit(1);
        }
        Commands::Sync { json } => {
            let snap = send_for_snapshot(&sock, PublicIpcRequest::SyncTelemetryWait, PROVIDER)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
            } else {
                print_status_summary(&snap);
            }
        }
        Commands::Probe { json } => {
            let snap = send_for_snapshot(&sock, PublicIpcRequest::RunLocalProbes, SHORT)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
            } else {
                println!(
                    "PROBES  ·  Mac loopback: {}  ·  Coding: {}",
                    snap.mac_binding_status, snap.allowances.coding_window_label
                );
                for gid in ["G9", "G10", "G12"] {
                    if let Some(g) = snap.gates.iter().find(|g| g.gate_id == gid) {
                        println!(
                            "  [{:<7}] {:<4}  {}  ({} · {})",
                            g.status.as_str(),
                            g.gate_id,
                            g.evidence_summary,
                            g.detail,
                            g.age_label
                        );
                    }
                }
            }
        }
        Commands::VerifyGates { account, gates } => {
            let profile_id = match account {
                Some(ref raw) => resolve_account_id(&sock, &db, raw)?,
                None => "per".to_string(),
            };
            let req_gates: Vec<String> = if gates.is_empty() {
                vec!["G10", "G8", "G5", "G6", "G7"]
                    .into_iter()
                    .map(str::to_string)
                    .collect()
            } else {
                gates.iter().map(|g| g.trim().to_ascii_uppercase()).collect()
            };
            let snap = send_for_snapshot(
                &sock,
                PublicIpcRequest::RunGateVerifiers {
                    profile_id: profile_id.clone(),
                    gates: req_gates.clone(),
                },
                Duration::from_secs(240),
            )?;
            println!("GATE VERIFIERS  ·  account: {profile_id}");
            for gid in &req_gates {
                if let Some(g) = snap.gates.iter().find(|g| g.gate_id == *gid) {
                    println!(
                        "  [{:<7}] {:<4}  {}  ({} · {})",
                        g.status.as_str(),
                        g.gate_id,
                        g.evidence_summary,
                        g.detail,
                        g.age_label
                    );
                }
            }
            print_status_summary(&snap);
        }
        Commands::RecordBalance(_) => {
            eprintln!(
                "Manual balance entry is retired in Release 2.0. Admission uses direct colab_checks via 'ultra sync' or 'ultra refresh-colab'."
            );
            std::process::exit(1);
        }
        Commands::RecordFlow {
            owner,
            video,
            music,
            note,
        } => {
            let request = PublicIpcRequest::RecordFlowUsage {
                owner_id: owner,
                video_delta: video,
                music_delta: music,
                note,
            };
            send_and_print(&sock, request, SHORT)?;
        }
        Commands::RecordGcp {
            owner,
            route,
            usd,
            project_id,
            account,
        } => {
            if !usd.is_finite() || usd <= 0.0 {
                return Err("GCP USD spend must be finite and strictly positive".into());
            }
            let account_id = match account {
                Some(ref raw) => Some(resolve_account_id(&sock, &db, raw)?),
                None => None,
            };
            let cost_uusd = MicroUsd((usd * 1_000_000.0).round() as i64);
            let request = PublicIpcRequest::RecordGcpSpend {
                account_id,
                owner_id: owner,
                project_id,
                route,
                cost_uusd,
            };
            send_and_print(&sock, request, SHORT)?;
        }
        Commands::Account { action } => {
            handle_account_command(&sock, &db, action)?;
        }
        Commands::Demo => {
            run_acceptance_demo()?;
        }
        Commands::Gce { action } => match action {
            GceAction::Approve(_) => {
                eprintln!("{APPROVAL_IN_APP}");
                std::process::exit(1);
            }
            GceAction::Status { json } => {
                let resp = send_v4(&sock, PublicIpcRequest::GetGceStatus, SHORT)?;
                match resp {
                    PublicIpcResponse {
                        ok: true,
                        payload: PublicIpcPayload::GceStatus(status),
                        ..
                    } => {
                        if json {
                            println!("{}", serde_json::to_string_pretty(&status)?);
                        } else {
                            println!(
                                "GCE builds: {} open, {} total, {} pending approval(s)",
                                status.open_count,
                                status.gce_leases.len(),
                                status.pending_gce_approvals.len()
                            );
                            for l in &status.gce_leases {
                                println!(
                                    "  {}  {:<17}  {}  {}  {}  res={}  settled={}",
                                    l.lease_id,
                                    l.state.short_label(),
                                    l.owner_id,
                                    l.machine_type,
                                    l.instance_name,
                                    l.reserved_uusd.format_usd(),
                                    l.settled_uusd
                                        .map(|u| u.format_usd())
                                        .unwrap_or_else(|| "-".into())
                                );
                            }
                        }
                    }
                    other => exit_refused(&other),
                }
            }
            GceAction::Request {
                spec_json,
                approval_id,
                build_id,
                ttl,
                tail,
            } => {
                let raw = std::fs::read_to_string(&spec_json)?;
                let spec: ultra_domain::GceBuildSpec = serde_json::from_str(&raw)?;
                let resp = send_v4(
                    &sock,
                    PublicIpcRequest::RequestGceBuild(ultra_contract::GceLeaseRequest {
                        spec,
                        ttl_s: Seconds(ttl),
                        tail_s: tail.map(Seconds),
                        approval_id,
                        build_id,
                    }),
                    Duration::from_secs(30),
                )?;
                match resp {
                    PublicIpcResponse {
                        ok: true,
                        payload: PublicIpcPayload::GceBuildAdmitted { lease_id, decision },
                        ..
                    } => {
                        println!(
                            "Admitted GCE build {lease_id} (reserved {})",
                            decision.reserved_uusd.format_usd()
                        );
                    }
                    PublicIpcResponse {
                        payload: PublicIpcPayload::GceBuildRejected { decision },
                        ..
                    } => {
                        eprintln!("GCE build rejected: {:?}", decision.reasons);
                        std::process::exit(1);
                    }
                    other => exit_refused(&other),
                }
            }
            GceAction::Stop { lease_ids, reason } => {
                let resp = send_v4(
                    &sock,
                    PublicIpcRequest::StopGceBuilds { lease_ids, reason },
                    SHORT,
                )?;
                match resp {
                    PublicIpcResponse {
                        ok: true,
                        payload:
                            PublicIpcPayload::StopAccepted {
                                outcome,
                                affected_lease_ids,
                                ..
                            },
                        ..
                    } => {
                        println!(
                            "{}: {} GCE lease(s) ({})",
                            outcome.label(),
                            affected_lease_ids.len(),
                            affected_lease_ids.join(", ")
                        );
                    }
                    other => exit_refused(&other),
                }
            }
        },
    }
    Ok(())
}

/// First acceptance demonstration (Astra 6.3 recommendation):
/// 1) Rejects unsafe concurrent leases (G4+v6e-1 = 19,884 > 18,000; A100+v5e-1 = 18,711 > 18,000;
///    40.0 CU Hard Cliff overrun protection).
/// 2) Recovers cleanly from an interrupted shutdown across a simulated 600 s macOS sleep gap.
fn run_acceptance_demo() -> Result<(), Box<dyn std::error::Error>> {
    let t0 = 1_797_000_000i64;
    let writer = LedgerWriter::open_in_memory(t0)?;
    let sqlite_v = writer.sqlite_version()?;
    let mut eng = CockpitEngine::new(writer, AdmissionPolicy::default());
    for n in 1..=12 {
        eng.record_gate(
            &format!("G{n}"),
            GateStatus::Pass,
            if n <= 3 { Some(960) } else { None },
            "demo verified",
            "offline demo pass",
            t0,
        )?;
    }
    eng.record_balance_refresh(MilliCu(750_000), t0, 30)?;
    eng.record_bench_receipt(
        &BenchReceipt {
            receipt_id: "exp-12".into(),
            model_rev: "c9d02830".into(),
            experiment: "NVFP4 L20-23".into(),
            kl_divergence: 0.0021,
            ppl_delta_pct: 0.532,
            delta_nll: 0.03,
            tier4_passed: 21,
            tier4_total: 22,
        },
        t0,
    )?;

    println!("=== ULTRA-COCKPIT ACCEPTANCE DEMO (SQLite {sqlite_v} STRICT + WAL) ===");

    // Step 1: Admit safe G4 lease
    let (gpu_id, dec1) = eng.request_lease(
        "demo-g4",
        "TPSExperiments",
        Accelerator::G4Blackwell,
        Seconds(2_100),
        None,
        "DSpark D1-D8 judge",
        None,
        t0 + 1,
    )?;
    let gpu_id = gpu_id.ok_or("expected safe G4 lease to be admitted")?;
    eng.transition_lease(&gpu_id, LeaseState::Starting, t0 + 2, "starting")?;
    eng.transition_lease(&gpu_id, LeaseState::Active, t0 + 5, "active")?;
    println!(
        "[1] Admitted safe G4 lease {gpu_id}: reserved={} mCU, tail={}s",
        dec1.proposed_reserved_mcu.0, dec1.effective_tail_s.0
    );

    // Step 2: Reject unsafe G4 + TPU v6e-1 burst (19,884 > 18,000)
    let (bad_id, bad_dec) = eng.request_lease(
        "demo-unsafe-burst",
        "abliteration-studio",
        Accelerator::TpuV6e1,
        Seconds(1_800),
        None,
        "Gemma burst",
        None,
        t0 + 10,
    )?;
    assert!(bad_id.is_none() && !bad_dec.allowed);
    println!(
        "[2] REJECTED unsafe G4 + TPU v6e-1 ({} > 18,000 mCU/h): {:?}",
        bad_dec.combined_rate_mcu_h.0, bad_dec.reasons
    );

    // Step 3: Record clock sample, trigger stop, simulate 600 s macOS sleep gap before release confirms
    let c0 = ClockSample {
        boot_uuid: "demo-boot-01".into(),
        uptime_ns: 100_000_000_000,
        monotonic_ns: 100_000_000_000,
        wall_s: t0 + 15,
    };
    eng.reaper_clock_tick(&c0, 5)?;
    let (outcome, stopped, outbox_ids) =
        eng.request_stop("demo-stop", Some(&gpu_id), "operator stop", t0 + 20)?;
    println!(
        "[3] Stop recorded ({}): lease={:?}, outbox_ids={:?} (1,200s settle NOT started yet)",
        outcome.label(),
        stopped,
        outbox_ids
    );

    let c1 = ClockSample {
        boot_uuid: "demo-boot-01".into(),
        uptime_ns: 110_000_000_000,    // +10s awake
        monotonic_ns: 710_000_000_000, // +610s continuous -> 600s sleep gap!
        wall_s: t0 + 625,
    };
    let (det, affected) = eng.reaper_clock_tick(&c1, 5)?;
    assert_eq!(det, SleepDetection::SleepGapDetected { sleep_gap_s: 600 });
    let snapshot = eng.capture_snapshot(t0 + 625, true, synthetic_doctor_report(t0 + 625, true))?;
    assert_eq!(snapshot.active_leases.len(), 1);
    assert_eq!(snapshot.active_leases[0].state, LeaseState::Unknown);
    assert_eq!(snapshot.active_leases[0].release_confirmed_wall_s, None);
    assert!(snapshot.reconciliation_pending);
    assert_eq!(snapshot.combined_rate_mcu_h, MilliCu(12_880));
    assert_eq!(
        snapshot.admission_state,
        ultra_contract::AdmissionBannerState::Blocked
    );
    assert!(
        snapshot.recent_events.iter().any(|e| e.wall_s == t0 + 625),
        "expected sleep-gap interruption audit event at t0 + 625"
    );
    println!(
        "[4] macOS sleep gap detected ({det:?}): affected={affected:?} moved to UNKNOWN. Admission is blocked."
    );

    // Step 4: Verify admission blocked during reconciliation
    let (_, held_dec) = eng.request_lease(
        "demo-during-recon",
        "t3code-voice",
        Accelerator::L4Ada,
        Seconds(600),
        None,
        "should block",
        None,
        t0 + 630,
    )?;
    assert!(!held_dec.allowed);
    println!(
        "[5] Admission blocked during reconciliation: {:?}",
        held_dec.reasons
    );

    // Step 5: Provider confirms teardown -> starts 1,200 s cooldown -> post-cooldown balance refresh -> RELEASED
    eng.confirm_release(&gpu_id, t0 + 640)?;
    eng.clear_reconciliation(t0 + 641, "provider confirmed teardown")?;
    assert!(eng.finalize_settlement(&gpu_id, t0 + 900).is_err());
    eng.record_balance_refresh(MilliCu(744_000), t0 + 1_850, 30)?;
    eng.finalize_settlement(&gpu_id, t0 + 1_851)?;
    let snap = eng.capture_snapshot(t0 + 1_852, true, synthetic_doctor_report(t0 + 1_852, true))?;
    println!(
        "[6] Simulated release after the 1,200 s interval: ADMISSION={:?} ({})",
        snap.admission_state, snap.admission_reason
    );
    Ok(())
}

fn format_signed_uusd(micro: i64) -> String {
    if micro < 0 {
        format!("-{}", MicroUsd(micro.saturating_abs()).format_usd())
    } else {
        MicroUsd(micro).format_usd()
    }
}

fn print_status_summary(snap: &CockpitSnapshot) {
    println!(
        "ADMISSION   {:?}   {}   (Ledger age {}s)",
        snap.admission_state, snap.admission_reason, snap.ledger_age_s
    );
    if let Some(alert) = &snap.stop_worker_alert {
        println!("ATTENTION   {alert}");
    }
    println!(
        "Mac: {}  |  Colab socket evidence: {:?}",
        snap.mac_binding_status, snap.colab_socket_evidence
    );
    println!(
        "Local rate limit: {} / {} mCU/h  |  Outbox: {} pending  |  Settlement: {}",
        snap.combined_rate_mcu_h.0,
        snap.max_combined_rate_mcu_h.0,
        snap.outbox_pending.len(),
        snap.settlement.label
    );
    println!(
        "Colab: {} (floor {} CU)  |  GCP incl. holds: {} / {} (hr {})",
        if snap.allowances.colab_balance_recorded {
            format!(
                "{} CU",
                snap.allowances.colab_available_mcu.format_cu_short()
            )
        } else {
            "No current Google reading".into()
        },
        snap.allowances.colab_floor_mcu.format_cu_short(),
        snap.allowances.gcp_spent_uusd.format_usd(),
        snap.allowances.gcp_active_cap_uusd.format_usd(),
        snap.allowances.gcp_hourly_uusd.format_usd(),
    );
    if !snap.accounts.is_empty() {
        println!("Accounts ({}):", snap.accounts.len());
        for acct in &snap.accounts {
            let cu_label = if let Some(ref dup) = acct.duplicate_of_profile_id {
                format!("DUPLICATE of {dup}")
            } else if acct.colab_balance_recorded {
                format!("{} CU", acct.colab_available_mcu.format_cu())
            } else if let Some(issue) = acct
                .monitor
                .as_ref()
                .and_then(|m| m.check.as_ref())
                .and_then(|c| c.issue)
            {
                format!("{issue:?}")
            } else {
                "unverified".into()
            };
            let tier = acct
                .monitor
                .as_ref()
                .and_then(|m| m.check.as_ref())
                .and_then(|c| c.inventory.tier.as_deref())
                .unwrap_or("-");
            let agy_tag = match acct.agy.as_ref() {
                Some(a) if a.is_active_cli_account => "agy:live",
                Some(a) if a.quota.is_some() => "agy:cached",
                _ => "agy:inactive",
            };
            println!(
                "  [{:<3}] {:<10} {:<16} tier={:<10} gcp={}/{}  {}",
                acct.profile.short_code,
                acct.profile.alias,
                cu_label,
                tier,
                acct.gcp_spent_uusd.format_usd(),
                acct.gcp_active_cap_uusd.format_usd(),
                agy_tag
            );
        }
    }
    println!("Coding window: {}", snap.allowances.coding_window_label);
    if let Some(q) = &snap.agy_quota
        && q.ok
    {
        for b in &q.buckets {
            let reset = b.reset_iso.as_deref().unwrap_or("rolling/full");
            println!(
                "  agy  {:<22} {:<7} {:>3}% remaining (reset {})",
                b.group, b.window, b.remaining_pct, reset
            );
        }
    }
    if let Some(b) = &snap.gcp_billing {
        if let Some(err) = &b.error {
            println!("BigQuery billing ({}): ERROR {err}", b.source_label);
        } else {
            println!(
                "BigQuery ({}): gross {}  credits {}  net {}  (hr {}, export {})",
                b.invoice_month,
                b.gross_uusd.format_usd(),
                format_signed_uusd(b.credits_uusd),
                format_signed_uusd(b.net_uusd),
                b.hourly_gross_uusd.format_usd(),
                b.latest_export_time.as_deref().unwrap_or("n/a"),
            );
            for svc in b.top_services.iter().take(5) {
                if svc.gross_uusd.0 > 0 || svc.credits_uusd != 0 {
                    println!(
                        "  bq   {:<22} gross {}  credits {}  ({})",
                        svc.service_name,
                        svc.gross_uusd.format_usd(),
                        format_signed_uusd(svc.credits_uusd),
                        svc.project_id
                    );
                }
            }
        }
    }
    if let Some(c) = &snap.colab_api {
        if let Some(m) = &c.monitor {
            if let Some(check) = &m.check {
                println!(
                    "Account check   {:?}  {:?}  {}  {}",
                    check.auth,
                    check.stage,
                    check
                        .account_id
                        .as_deref()
                        .unwrap_or("unknown")
                        .chars()
                        .take(10)
                        .collect::<String>(),
                    check.issue.map_or_else(
                        || if m.stale {
                            "stale".into()
                        } else {
                            "connected".into()
                        },
                        |e| format!("{e:?}")
                    )
                );
            } else if m.storage_error {
                println!("Colab ledger write failed");
            } else {
                println!("No account check since startup");
            }
            if let Some(r) = m.history.first() {
                println!(
                    "Last good reading   {} CU   {} CU/h   {} assignments   {} s ago",
                    r.balance_mcu.format_cu(),
                    r.rate_mcu_h.format_cu(),
                    r.active_assignments,
                    snap.ledger_age_s
                );
            }
            if let Some(r) = &m.manual {
                println!("Manual entry   {} CU", r.balance_mcu.format_cu());
            }
            if let Some(minutes) = m.estimated_minutes {
                println!(
                    "Estimated time to the reserve floor   {} h {} min",
                    minutes / 60,
                    minutes % 60
                );
            }
            println!(
                "Local reservations   {} CU   Pending charges   {} CU",
                m.local_reserved_mcu.format_cu(),
                m.pending_mcu.format_cu()
            );
        }
        if c.checked_wall_s.is_some() {
            println!(
                "Colab APIs ({}): {}  [colaboratory={}, notebook={}, billingbudgets={}, cli={}]",
                c.project_id,
                c.summary,
                c.colaboratory_enabled,
                c.notebook_enabled,
                c.billing_budgets_enabled,
                c.colab_cli_installed
            );
        }
    }
    if !snap.local_services.is_empty() {
        println!("Local services:");
        for svc in &snap.local_services {
            let state = if svc.ok { "UP" } else { "DOWN" };
            let ms = svc
                .latency_ms
                .map(|m| format!("{m}ms"))
                .unwrap_or_else(|| "-".into());
            println!(
                "  [{:<4}] {:<16} {:<26} {} ({ms})",
                state, svc.label, svc.endpoint, svc.status_text
            );
        }
    }
    print_runtime_control(snap);
}

/// The Release 2.0 views. Each section shows only when the daemon sends data for it.
fn print_runtime_control(snap: &CockpitSnapshot) {
    if !snap.runtime_leases.is_empty() {
        println!("Runtimes ({}):", snap.runtime_leases.len());
        for lease in &snap.runtime_leases {
            println!(
                "  {}  {:?}  {}/{}  {}  reserved {} CU  ttl {} s{}{}",
                lease.lease_id,
                lease.state,
                lease.profile_id,
                lease.owner_id,
                lease.hardware_key,
                lease.reserved_mcu.format_cu(),
                lease.ttl_s.0,
                if lease.stop_requested_wall_s.is_some() {
                    "  stop requested"
                } else {
                    ""
                },
                if lease.quarantined {
                    "  quarantined"
                } else {
                    ""
                }
            );
        }
    }
    if !snap.stop_timelines.is_empty() {
        println!("Stops ({}):", snap.stop_timelines.len());
        for stop in &snap.stop_timelines {
            let stages: Vec<String> = stop
                .events
                .iter()
                .map(|event| format!("{:?}", event.stage))
                .collect();
            println!(
                "  {}  {}  (attempts {}){}{}{}",
                stop.lease_id,
                stages.join(" > "),
                stop.attempts,
                if stop.provider_acceptance_not_observed {
                    "  provider acceptance not observed"
                } else {
                    ""
                },
                stop.cooldown_remaining_s
                    .map(|s| format!("  cooldown {s} s"))
                    .unwrap_or_default(),
                if stop.manual_action_required {
                    "  MANUAL ACTION REQUIRED"
                } else {
                    ""
                }
            );
        }
    }
    if !snap.hardware_catalog.is_empty() {
        println!("Hardware ({}):", snap.hardware_catalog.len());
        for item in &snap.hardware_catalog {
            println!(
                "  {:<40} {:<14} {}",
                item.hardware_key,
                if item.allocatable {
                    "allocatable"
                } else if item.eligible {
                    "eligible"
                } else {
                    "not eligible"
                },
                item.calibrated_rate_mcu_h.map_or_else(
                    || "rate not calibrated".into(),
                    |rate| format!("{} CU/h", rate.format_cu())
                )
            );
        }
    }
    if !snap.pending_approvals.is_empty() {
        println!("Approvals ({}):", snap.pending_approvals.len());
        for approval in &snap.pending_approvals {
            println!(
                "  {}  {:?}  {}/{}  {}  ttl {} s  {} CU  expires in {} s{}",
                approval.approval_id,
                approval.kind,
                approval.profile_id,
                approval.owner_id,
                approval.hardware_key,
                approval.max_ttl_s.0,
                approval.max_reservation_mcu.format_cu(),
                approval.expires_wall_s.saturating_sub(now_wall_s()).max(0),
                approval
                    .consumed_by_lease_id
                    .as_deref()
                    .map(|lease| format!("  used by {lease}"))
                    .unwrap_or_default()
            );
        }
    }
}

fn print_shm_status_summary(copy: &StatusShmCopy) {
    let avail_cu = MilliCu(copy.colab_available_mcu).format_cu_short();
    let floor_cu = MilliCu(copy.colab_floor_mcu).format_cu_short();
    let spent = MicroUsd(copy.gcp_spent_uusd).format_usd();
    let hourly = MicroUsd(copy.gcp_hourly_uusd).format_usd();
    println!(
        "ADMISSION   {:?}   pid={} seq={} age={}s  [mmap-shm]",
        copy.admission_state, copy.daemon_pid, copy.snapshot_seq, copy.ledger_age_s
    );
    println!(
        "Local rate limit: {} / {} mCU/h  |  Active lanes: {}  |  Outbox: {} pending  |  Socket: {:?}  |  Reconcile: {}",
        copy.combined_rate_mcu_h,
        copy.max_combined_rate_mcu_h,
        copy.active_lease_count,
        copy.outbox_pending_count,
        copy.colab_socket_evidence,
        if copy.reconciliation_pending {
            "pending"
        } else {
            "clear"
        }
    );
    println!(
        "Colab: {}  (floor {} CU)  |  GCP incl. holds: {} (hr {})",
        if copy.colab_balance_recorded {
            format!("{avail_cu} CU")
        } else {
            "No current Google reading".into()
        },
        floor_cu,
        spent,
        hourly
    );
    if copy.account_count > 0 {
        let mut parts = Vec::new();
        for slot in copy
            .accounts
            .iter()
            .take((copy.account_count as usize).min(copy.accounts.len()))
        {
            if !slot.enabled {
                continue;
            }
            let code = slot.short_code_str();
            let val = if slot.duplicate_subject {
                "DUP".to_string()
            } else if slot.balance_recorded && !slot.stale {
                format!("{} CU", MilliCu(slot.colab_available_mcu).format_cu_short())
            } else {
                "—".to_string()
            };
            parts.push(format!("{code}: {val}"));
        }
        if !parts.is_empty() {
            println!("Accounts: {}", parts.join("  |  "));
        }
    }
}

fn resolve_account_profile(
    sock: &Path,
    db: &Path,
    query: &str,
) -> Result<AccountProfileView, String> {
    let needle = query.trim().to_ascii_lowercase();
    let snap = fetch_snapshot(sock, db, false).or_else(|_| fetch_snapshot(sock, db, true))?;
    if let Some(found) = snap.accounts.into_iter().find(|a| {
        a.profile.profile_id.eq_ignore_ascii_case(&needle)
            || a.profile.alias.eq_ignore_ascii_case(&needle)
            || a.profile.short_code.eq_ignore_ascii_case(&needle)
    }) {
        return Ok(found.profile);
    }
    Err(format!(
        "Account '{query}' not found. Run `ultra account list` to see configured accounts."
    ))
}

fn resolve_account_id(sock: &Path, db: &Path, query: &str) -> Result<String, String> {
    Ok(resolve_account_profile(sock, db, query)?.profile_id)
}

fn resolve_colab_python() -> Result<PathBuf, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in ["colab", "google-colab-cli"] {
                let p = dir.join(name);
                if p.is_file() {
                    candidates.push(p);
                }
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for rel in [".local/bin/colab", ".local/bin/google-colab-cli"] {
            let p = home.join(rel);
            if p.is_file() {
                candidates.push(p);
            }
        }
    }
    for cli in candidates {
        if let Ok(canon) = cli.canonicalize()
            && let Some(py) = canon.parent().map(|d| d.join("python"))
            && py.is_file()
        {
            return Ok(py);
        }
    }
    Err("google-colab-cli is not installed (expected `colab` in PATH or ~/.local/bin/colab)".into())
}

fn run_interactive_colab_auth(profile: &AccountProfileView) -> Result<(), Box<dyn std::error::Error>> {
    let python = resolve_colab_python()?;
    println!(
        "Authenticating '{}' ({}) into isolated macOS Keychain slot ({} / {}).",
        profile.alias, profile.short_code, profile.keychain_service, profile.keychain_account
    );
    println!("Open the URL below in the browser profile signed into your '{}' Google AI Ultra account.\n", profile.alias);

    let script = r#"
import hashlib, json, os, sys
from importlib import resources
from keyring.backends.macOS import Keyring
from google.auth.transport.requests import AuthorizedSession
from colab_cli import auth as colab_auth

service = os.environ["ULTRA_KEYCHAIN_SERVICE"]
account = os.environ["ULTRA_KEYCHAIN_ACCOUNT"]
config_path = os.path.expanduser("~/.colab-cli-oauth-config.json")
client_config = None
if os.path.exists(config_path):
    with open(config_path, "r") as f:
        client_config = json.load(f)
else:
    cfg = resources.files("colab_cli").joinpath("oauth_config.json")
    if cfg.is_file():
        client_config = json.loads(cfg.read_text())
if not client_config:
    print("Error: Could not locate google-colab-cli OAuth client config.", file=sys.stderr)
    sys.exit(1)

creds = colab_auth._run_remote_flow(client_config)
with AuthorizedSession(creds, max_refresh_attempts=0) as session:
    resp = session.get("https://openidconnect.googleapis.com/v1/userinfo", timeout=(3, 10))
    resp.raise_for_status()
    sub = resp.json()["sub"]
digest = hashlib.sha256(sub.encode()).hexdigest()
Keyring().set_password(service, account, creds.to_json())
print(f"Saved OAuth credential to Keychain ({service} / {account}). Subject digest: {digest[:10]}")
"#;

    let status = Command::new(&python)
        .args(["-I", "-B", "-c", script])
        .env("ULTRA_KEYCHAIN_SERVICE", &profile.keychain_service)
        .env("ULTRA_KEYCHAIN_ACCOUNT", &profile.keychain_account)
        .status()?;
    if !status.success() {
        return Err(format!("OAuth sign-in failed with exit status {status}").into());
    }
    Ok(())
}

fn handle_account_command(
    sock: &Path,
    db: &Path,
    action: AccountAction,
) -> Result<(), Box<dyn std::error::Error>> {
    match action {
        AccountAction::List { offline_ro, json } => {
            let snap = fetch_snapshot(sock, db, offline_ro)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snap.accounts)?);
            } else {
                println!(
                    "{:<6} {:<12} {:<5} {:<16} {:<26} {:<12}",
                    "ID", "Alias", "Code", "Balance", "Keychain Slot", "Agy"
                );
                for acct in &snap.accounts {
                    let bal = if let Some(ref dup) = acct.duplicate_of_profile_id {
                        format!("DUP({dup})")
                    } else if acct.colab_balance_recorded {
                        format!("{} CU", acct.colab_available_mcu.format_cu())
                    } else {
                        "sign-in req".into()
                    };
                    let agy_label = match acct.agy.as_ref() {
                        Some(a) if a.is_active_cli_account => "live",
                        Some(a) if a.quota.is_some() => "cached",
                        _ => "inactive",
                    };
                    println!(
                        "{:<6} {:<12} {:<5} {:<16} {:<26} {:<12}",
                        acct.profile.profile_id,
                        acct.profile.alias,
                        acct.profile.short_code,
                        bal,
                        format!(
                            "{}/{}",
                            acct.profile.keychain_service, acct.profile.keychain_account
                        ),
                        agy_label
                    );
                }
            }
        }
        AccountAction::Add(_) => {
            eprintln!("ultra: {APPROVAL_IN_APP}");
            std::process::exit(1);
        }
        AccountAction::Auth { account } => {
            let profile = resolve_account_profile(sock, db, &account)?;
            run_interactive_colab_auth(&profile)?;
            match send_v4(
                sock,
                PublicIpcRequest::RefreshColabAccount {
                    profile_id: profile.profile_id.clone(),
                },
                PROVIDER,
            ) {
                Ok(PublicIpcResponse {
                    ok: true,
                    payload: PublicIpcPayload::Snapshot(snap),
                    ..
                }) => {
                    if let Some(acct) = snap
                        .accounts
                        .iter()
                        .find(|a| a.profile.profile_id == profile.profile_id)
                    {
                        if let Some(ref dup) = acct.duplicate_of_profile_id {
                            println!(
                                "WARNING: '{}' authenticated as the SAME Google account as '{dup}'. Re-run `ultra account auth {}` with the other Google account.",
                                acct.profile.alias, acct.profile.alias
                            );
                        } else if acct.colab_balance_recorded {
                            println!(
                                "Verified '{}': {} CU live in Ultra Cockpit.",
                                acct.profile.alias,
                                acct.colab_available_mcu.format_cu()
                            );
                        } else {
                            println!(
                                "Credential saved for '{}'. Run `ultra status` to inspect the live reading.",
                                acct.profile.alias
                            );
                        }
                    }
                }
                Ok(other) => {
                    println!(
                        "Credential saved. Daemon refresh returned: {}",
                        serde_json::to_string(&other)?
                    );
                    if let PublicIpcPayload::Error { code, .. } = &other.payload
                        && let Some(hint) = refusal_hint(code)
                    {
                        eprintln!("{hint}");
                    }
                }
                Err(_) => {
                    println!(
                        "Credential saved for '{}'. Start `ultra-daemon` to begin live polling.",
                        profile.alias
                    );
                }
            }
        }
        AccountAction::SetAgy { account } => set_active_agy(sock, db, &account)?,
    }
    Ok(())
}
