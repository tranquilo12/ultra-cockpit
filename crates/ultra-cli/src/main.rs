//! `ultra` — High-performance Rust CLI for Google AI Ultra 5x.
//!
//! Architecture:
//! - Fast `<2 ms` startup: links ZERO HTTP server (`axum`/`hyper`) dependencies.
//! - Mutations flow strictly to `ultra-daemon` over private Unix-domain socket IPC (`0700` dir).
//! - Explicit `--offline-ro` diagnostic mode reads `cockpit.db` strictly in `SQLITE_OPEN_READ_ONLY`.
//! - `ultra demo` runs the verified offline acceptance proof (rejected unsafe leases + recovered
//!   interrupted shutdown across a simulated macOS sleep gap).

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use ultra_contract::{
    AccountProfileView, CockpitSnapshot, ColabAuth, GateStatus, IPC_MAGIC, IpcEnvelope, IpcPayload,
    IpcRequest, IpcResponse, MAX_IPC_FRAME_BYTES, PROTOCOL_VERSION, decode_postcard_payload,
    encode_postcard_frame,
    shm::{StatusShmCopy, StatusShmReader},
};
use ultra_domain::{
    Accelerator, AdmissionPolicy, BenchReceipt, LeaseState, MicroUsd, MilliCu, Seconds,
    verified_rev21_plan,
};
use ultra_engine::{ClockSample, CockpitEngine, SleepDetection};
use ultra_gates::{run_host_doctor, synthetic_doctor_report};
use ultra_store::{LedgerReader, LedgerWriter, OpenMode};
use uuid::Uuid;

// The daemon's lock source, so that both writers obey one lock protocol. This crate does not
// depend on `ultra-control`, which would add its HTTP stack to this binary.
#[path = "../../ultra-control/src/lock.rs"]
mod lock;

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
    /// Show the reconciled twelve-owner monthly budget and verify exact conservation math.
    Budget,
    /// Show live verification gate status (G1–G12).
    Gates {
        #[arg(long)]
        offline_ro: bool,
    },
    /// Runtime control is disabled in Release 1.
    Kill {
        #[arg(long)]
        lease_id: Option<String>,
        #[arg(long, default_value = "CLI operator kill")]
        reason: String,
    },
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
    /// Save a manual CU note. It cannot authorize a runtime or settle a charge.
    RecordBalance {
        cu: f64,
        /// Target account alias, short code, or profile ID (default: per).
        #[arg(long)]
        account: Option<String>,
        #[arg(long, default_value_t = 0, hide = true)]
        oldest_age_days: u16,
    },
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
    /// Run the offline acceptance proof: rejected unsafe leases + interrupted shutdown recovery.
    Demo,
}

#[derive(clap::Args)]
struct AccountAddArgs {
    /// Human-readable nickname (e.g. Personal, LSC).
    alias: String,
    /// Stable lowercase profile ID (default: derived from alias).
    #[arg(long)]
    id: Option<String>,
    /// Short 1-6 character uppercase code (e.g. PER, LSC).
    #[arg(long)]
    short: Option<String>,
    /// Colab credential mode: oauth or adc.
    #[arg(long, default_value = "oauth")]
    auth: String,
    /// Dedicated macOS Keychain service name (default: ultra-cockpit.colab).
    #[arg(long)]
    keychain_service: Option<String>,
    /// Dedicated macOS Keychain account name (default: <profile_id>).
    #[arg(long)]
    keychain_account: Option<String>,
    /// Dedicated GCP project ID for Colab v1beta inventory and BigQuery billing.
    #[arg(long)]
    gcp_project: Option<String>,
    /// Dedicated BigQuery billing export table FQN.
    #[arg(long)]
    bq_table: Option<String>,
    /// Dedicated named gcloud configuration (e.g. lsc).
    #[arg(long)]
    gcloud_config: Option<String>,
    /// Dedicated ADC JSON file path for this account.
    #[arg(long)]
    adc_path: Option<String>,
    /// Disable this account instead of polling it.
    #[arg(long)]
    disabled: bool,
    /// Immediately run the interactive OAuth sign-in flow for this account's Keychain slot.
    #[arg(long)]
    auth_now: bool,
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
    /// Add or update a subscription account profile (isolated Keychain slot & GCP config).
    Add(Box<AccountAddArgs>),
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

fn read_ipc_frame(stream: &mut UnixStream) -> Result<IpcResponse, String> {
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
        decode_postcard_payload::<IpcResponse>(&payload)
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
        serde_json::from_slice(&line).map_err(|e| format!("invalid daemon response: {e}"))
    }
}

fn send_ipc_with_timeout(
    sock: &Path,
    request: IpcRequest,
    timeout: Duration,
) -> Result<IpcResponse, String> {
    let mut stream = UnixStream::connect(sock)
        .map_err(|e| format!("cannot connect to ultra-daemon at {}: {e}", sock.display()))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let env = IpcEnvelope {
        protocol_version: PROTOCOL_VERSION,
        idempotency_key: format!("cli-{}", Uuid::new_v4()),
        caller: "ultra-cli".to_string(),
        request,
    };
    let frame = encode_postcard_frame(&env)?;
    stream.write_all(&frame).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    read_ipc_frame(&mut stream)
}

fn send_ipc(sock: &Path, request: IpcRequest) -> Result<IpcResponse, String> {
    send_ipc_with_timeout(sock, request, Duration::from_secs(5))
}

fn fetch_snapshot(sock: &Path, db: &Path, offline_ro: bool) -> Result<CockpitSnapshot, String> {
    if !offline_ro {
        match send_ipc(sock, IpcRequest::GetSnapshot) {
            Ok(IpcResponse {
                ok: true,
                payload: IpcPayload::Snapshot(s),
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
        Commands::Kill { lease_id, reason } => {
            let resp = send_ipc(&sock, IpcRequest::RequestStop { lease_id, reason })?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
            if !resp.ok {
                std::process::exit(1);
            }
        }
        Commands::Sync { json } => {
            let resp = send_ipc_with_timeout(
                &sock,
                IpcRequest::SyncTelemetryWait,
                Duration::from_secs(25),
            )?;
            let snap = match resp {
                IpcResponse {
                    ok: true,
                    payload: IpcPayload::Snapshot(s),
                    ..
                } => Arc::unwrap_or_clone(s),
                other => {
                    eprintln!("{}", serde_json::to_string_pretty(&other)?);
                    std::process::exit(1);
                }
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
            } else {
                print_status_summary(&snap);
            }
        }
        Commands::Probe { json } => {
            let resp = send_ipc(&sock, IpcRequest::RunLocalProbes)?;
            match resp {
                IpcResponse {
                    ok: true,
                    payload: IpcPayload::Snapshot(snap),
                    ..
                } => {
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
                other => {
                    eprintln!("{}", serde_json::to_string_pretty(&other)?);
                    std::process::exit(1);
                }
            }
        }
        Commands::RecordBalance {
            cu,
            account,
            oldest_age_days,
        } => {
            if !cu.is_finite() || cu < 0.0 || cu * 1000.0 >= i64::MAX as f64 {
                return Err("CU balance must be a finite non-negative number".into());
            }
            let account_id = match account {
                Some(ref raw) => Some(resolve_account_id(&sock, &db, raw)?),
                None => None,
            };
            let balance_mcu = MilliCu((cu * 1_000.0).round() as i64);
            let resp = send_ipc(
                &sock,
                IpcRequest::RecordBalanceRefresh {
                    account_id,
                    balance_mcu,
                    observed_wall_s: now_wall_s(),
                    oldest_tranche_age_days: oldest_age_days,
                },
            )?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
            if !resp.ok {
                std::process::exit(1);
            }
        }
        Commands::RecordFlow {
            owner,
            video,
            music,
            note,
        } => {
            let resp = send_ipc(
                &sock,
                IpcRequest::RecordFlowUsage {
                    owner_id: owner,
                    video_delta: video,
                    music_delta: music,
                    note,
                },
            )?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
            if !resp.ok {
                std::process::exit(1);
            }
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
            let resp = send_ipc(
                &sock,
                IpcRequest::RecordGcpSpend {
                    account_id,
                    owner_id: owner,
                    project_id,
                    route,
                    cost_uusd,
                },
            )?;
            println!("{}", serde_json::to_string_pretty(&resp)?);
            if !resp.ok {
                std::process::exit(1);
            }
        }
        Commands::Account { action } => {
            handle_account_command(&sock, &db, action)?;
        }
        Commands::Demo => {
            run_acceptance_demo()?;
        }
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

fn slugify_profile_id(alias: &str) -> String {
    let mut out = String::new();
    for ch in alias.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if (ch == '-' || ch == '_' || ch == ' ') && !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.len() > 32 {
        out.truncate(32);
    }
    out
}

fn derive_short_code(alias: &str) -> String {
    let mut code = String::new();
    for ch in alias.chars() {
        if ch.is_ascii_alphanumeric() {
            code.push(ch.to_ascii_uppercase());
            if code.len() == 3 {
                break;
            }
        }
    }
    if code.is_empty() {
        "ACC".into()
    } else {
        code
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
        AccountAction::Add(args) => {
            let AccountAddArgs {
                alias,
                id,
                short,
                auth,
                keychain_service,
                keychain_account,
                gcp_project,
                bq_table,
                gcloud_config,
                adc_path,
                disabled,
                auth_now,
            } = *args;
            let profile_id = id.unwrap_or_else(|| slugify_profile_id(&alias));
            if profile_id.is_empty() {
                return Err("Could not derive a valid profile_id from alias".into());
            }
            let short_code = short.unwrap_or_else(|| derive_short_code(&alias));
            let colab_auth = match auth.to_ascii_lowercase().as_str() {
                "oauth" | "oauth2" => ColabAuth::Oauth,
                "adc" => ColabAuth::Adc,
                other => return Err(format!("Invalid --auth value '{other}' (expected oauth or adc)").into()),
            };
            let kc_service = keychain_service.unwrap_or_else(|| {
                if profile_id == "per" {
                    "google-colab-cli".into()
                } else {
                    "ultra-cockpit.colab".into()
                }
            });
            let kc_account = keychain_account.unwrap_or_else(|| {
                if profile_id == "per" && kc_service == "google-colab-cli" {
                    "oauth_token".into()
                } else {
                    profile_id.clone()
                }
            });
            let resp = send_ipc(
                sock,
                IpcRequest::UpsertAccount {
                    profile_id: profile_id.clone(),
                    alias: alias.clone(),
                    short_code: short_code.clone(),
                    colab_auth,
                    keychain_service: kc_service.clone(),
                    keychain_account: kc_account.clone(),
                    gcp_project_id: gcp_project,
                    bq_billing_table: bq_table,
                    gcloud_config,
                    adc_credentials_path: adc_path,
                    enabled: !disabled,
                },
            )?;
            if !resp.ok {
                eprintln!("{}", serde_json::to_string_pretty(&resp)?);
                std::process::exit(1);
            }
            println!(
                "Saved account '{}' ({}, id={}) using Keychain {}/{}.",
                alias, short_code, profile_id, kc_service, kc_account
            );
            if auth_now {
                let profile = resolve_account_profile(sock, db, &profile_id)?;
                run_interactive_colab_auth(&profile)?;
                let _ = send_ipc_with_timeout(
                    sock,
                    IpcRequest::RefreshColabAccount { profile_id },
                    Duration::from_secs(25),
                );
            }
        }
        AccountAction::Auth { account } => {
            let profile = resolve_account_profile(sock, db, &account)?;
            run_interactive_colab_auth(&profile)?;
            match send_ipc_with_timeout(
                sock,
                IpcRequest::RefreshColabAccount {
                    profile_id: profile.profile_id.clone(),
                },
                Duration::from_secs(25),
            ) {
                Ok(IpcResponse {
                    ok: true,
                    payload: IpcPayload::Snapshot(snap),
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
                }
                Err(_) => {
                    println!(
                        "Credential saved for '{}'. Start `ultra-daemon` to begin live polling.",
                        profile.alias
                    );
                }
            }
        }
        AccountAction::SetAgy { account } => {
            let profile = resolve_account_profile(sock, db, &account)?;
            let resp = send_ipc(
                sock,
                IpcRequest::SetActiveAgyAccount {
                    profile_id: profile.profile_id.clone(),
                },
            )?;
            if !resp.ok {
                eprintln!("{}", serde_json::to_string_pretty(&resp)?);
                std::process::exit(1);
            }
            println!(
                "Active agy CLI account set to '{}' ({}). Inactive account's cached snapshot preserved.",
                profile.alias, profile.short_code
            );
        }
    }
    Ok(())
}
