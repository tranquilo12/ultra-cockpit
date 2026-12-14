//! `ultra` — High-performance Rust CLI & Edward Tufte Ratatui TUI for Google AI Ultra 5x.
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::{CrosstermBackend, TestBackend};
use ultra_contract::{
    CockpitSnapshot, GateStatus, IPC_MAGIC, IpcEnvelope, IpcPayload, IpcRequest, IpcResponse,
    KillOutcome, MAX_IPC_FRAME_BYTES, PROTOCOL_VERSION, SearchHitView, decode_postcard_payload,
    encode_postcard_frame,
    shm::{StatusShmCopy, StatusShmReader},
};
use ultra_domain::{
    Accelerator, AdmissionPolicy, BenchReceipt, DataTier, LeaseState, MicroUsd, MilliCu,
    Provenance, Seconds, verified_rev21_plan,
};
use ultra_engine::{ClockSample, CockpitEngine, SleepDetection};
use ultra_gates::{run_host_doctor, synthetic_doctor_report};
use ultra_store::{LedgerReader, LedgerWriter, OpenMode, search_rag_db};
use ultra_tui::fixtures::{all_eleven_fixtures, fixture_both_lanes_active};
use ultra_tui::{
    AppState, InspectorTab, KillFlowState, Theme, ThemeName, ThemeProfile, UiAction,
    buffer_to_html_preview, draw, handle_key_event, layout,
};
use uuid::Uuid;

#[derive(Parser)]
#[command(
    name = "ultra",
    version,
    about = "Google AI Ultra 5x Safe Engine CLI & Edward Tufte Ratatui Cockpit"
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
    /// Send priority emergency stop (`X-Ultra-Kill`) over IPC to `ultra-daemon`.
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
    /// Record an observed Colab CU balance observation via `ultra-daemon`.
    RecordBalance {
        cu: f64,
        #[arg(long, default_value_t = 1)]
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
    },
    /// Run the offline acceptance proof: rejected unsafe leases + interrupted shutdown recovery.
    Demo,
    /// Launch the interactive Edward Tufte Ratatui TUI (or export deterministic HTML preview).
    Tui {
        /// Theme: tokyo-night (dark), catppuccin, rose-pine, dayfox (light), or mono.
        /// NO_COLOR forces mono. Press T in the TUI to cycle.
        #[arg(long)]
        theme: Option<String>,
        /// Use pure ASCII borders and markers instead of Unicode box-drawing glyphs.
        #[arg(long)]
        ascii: bool,
        /// Limit the visible terminal width in columns, including margins (minimum 64).
        #[arg(
            long,
            value_parser = clap::value_parser!(u16).range(i64::from(layout::MIN_WIDTH)..),
            conflicts_with_all = ["export_html", "export_review_html", "export_live_html"]
        )]
        width: Option<u16>,
        /// Explicit read-only diagnostic mode directly against cockpit.db when daemon is stopped.
        #[arg(long)]
        offline_ro: bool,
        /// Show sample jobs. Use [ and ] to change scenes. The default is 04.
        #[arg(long, num_args = 0..=1, default_missing_value = "04", conflicts_with = "offline_ro")]
        demo: Option<String>,
        /// Render deterministic TestBackend buffers to an HTML preview file and exit.
        #[arg(long, conflicts_with_all = ["export_review_html", "export_live_html"])]
        export_html: Option<PathBuf>,
        /// Render 10 representative Orbit frames into a compact visual review HTML sheet and exit.
        #[arg(long, conflicts_with_all = ["export_html", "export_live_html"])]
        export_review_html: Option<PathBuf>,
        /// Render live (non-demo) snapshot frames from daemon or --offline-ro into HTML and exit.
        #[arg(long, conflicts_with_all = ["export_html", "export_review_html", "demo"])]
        export_live_html: Option<PathBuf>,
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

fn read_ipc_frame(
    stream: &mut UnixStream,
    stop_flag: Option<&AtomicBool>,
) -> Result<IpcResponse, String> {
    let mut first1 = [0u8; 1];
    loop {
        if stop_flag.is_some_and(|f| f.load(Ordering::Relaxed)) {
            return Err("stopped".into());
        }
        match stream.read(&mut first1) {
            Ok(0) => return Err("daemon closed IPC socket".into()),
            Ok(_) => break,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) && stop_flag.is_some() =>
            {
                continue;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    if stop_flag.is_some() {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    }
    let mut second1 = [0u8; 1];
    stream.read_exact(&mut second1).map_err(|e| e.to_string())?;
    let first2 = [first1[0], second1[0]];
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
    read_ipc_frame(&mut stream, None)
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
                IpcResponse { ok: false, .. } => {
                    let ack = send_ipc(&sock, IpcRequest::SyncTelemetry)?;
                    if !ack.ok {
                        eprintln!("{}", serde_json::to_string_pretty(&ack)?);
                        std::process::exit(1);
                    }
                    fetch_snapshot(&sock, &db, false)?
                }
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
            oldest_age_days,
        } => {
            if !cu.is_finite() || cu < 0.0 {
                return Err("CU balance must be a finite non-negative number".into());
            }
            let balance_mcu = MilliCu((cu * 1_000.0).round() as i64);
            let resp = send_ipc(
                &sock,
                IpcRequest::RecordBalanceRefresh {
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
        } => {
            if !usd.is_finite() || usd <= 0.0 {
                return Err("GCP USD spend must be finite and strictly positive".into());
            }
            let cost_uusd = MicroUsd((usd * 1_000_000.0).round() as i64);
            let resp = send_ipc(
                &sock,
                IpcRequest::RecordGcpSpend {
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
        Commands::Demo => {
            run_acceptance_demo()?;
        }
        Commands::Tui {
            theme,
            ascii,
            width,
            offline_ro,
            demo,
            export_html,
            export_review_html,
            export_live_html,
        } => {
            let tui_theme = Theme::with_name_str(theme.as_deref(), ascii);

            if let Some(html_path) = export_html {
                export_tui_visual_sheet(&html_path, ascii)?;
                println!(
                    "Exported Ratatui TestBackend visual sheet to {}",
                    html_path.display()
                );
                return Ok(());
            }

            if let Some(review_path) = export_review_html {
                let requested_theme = theme.as_deref().and_then(ThemeName::parse);
                export_tui_review_sheet(&review_path, ascii, requested_theme)?;
                println!(
                    "Exported Orbit visual review sheet to {}",
                    review_path.display()
                );
                return Ok(());
            }

            if let Some(live_path) = export_live_html {
                let snap = fetch_snapshot(&sock, &db, offline_ro)?;
                let mut state = AppState::new(snap);
                state.offline_ro = offline_ro;
                let requested_theme = theme.as_deref().and_then(ThemeName::parse);
                export_live_tui_html(&live_path, state, ascii, requested_theme)?;
                println!(
                    "Exported live Orbit snapshot frames to {}",
                    live_path.display()
                );
                return Ok(());
            }

            let initial_state = if let Some(fix_name) = demo {
                Some(
                    ultra_tui::fixtures::demo(&fix_name)
                        .ok_or("Unknown demo. Use 01 through 11.")?,
                )
            } else if offline_ro {
                let mut state = AppState::new(fetch_snapshot(&sock, &db, true)?);
                state.offline_ro = true;
                Some(state)
            } else {
                // Use the same nonblocking IPC path for initial load and reconnect.
                None
            };

            run_interactive_tui(initial_state, tui_theme, width, &sock, &db)?;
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
    let view = AppState::new(snapshot);
    let prior = view.wake.as_ref().ok_or("Missing interruption record")?;
    assert_eq!(prior.previous, "GPU STOP_REQUESTED");
    assert_eq!(prior.time, t0 + 625);
    assert_eq!(prior.rate, "12880 mCU/h");
    assert_eq!(view.snapshot.active_leases[0].state, LeaseState::Unknown);
    assert_eq!(
        view.snapshot.active_leases[0].release_confirmed_wall_s,
        None
    );
    assert_eq!(
        view.admission().0,
        ultra_contract::AdmissionBannerState::Hold
    );
    println!(
        "[4] macOS sleep gap detected ({det:?}): affected={affected:?} moved to UNKNOWN; admission HELD"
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
        "[6] Recovered cleanly after 1,200s settle + balance refresh: ADMISSION={:?} ({})",
        snap.admission_state, snap.admission_reason
    );
    Ok(())
}

/// Export real `TestBackend` Ratatui buffers into a self-contained Tufte HTML preview page.
fn export_tui_visual_sheet(path: &Path, ascii: bool) -> Result<(), Box<dyn std::error::Error>> {
    use ultra_tui::InspectorTab;
    let mut frames = String::new();
    let mut states = all_eleven_fixtures();
    let mut preview = fixture_both_lanes_active();
    preview.select_tab(ultra_tui::InspectorTab::Preview);
    states.push(("12_gpu_preview", preview));
    for (name, mut state) in states {
        state.demo = true;
        let id = &name[..2];
        if id != "12" {
            state = ultra_tui::fixtures::demo(id).ok_or("Unknown gallery fixture")?;
        }
        let mut pages = vec![("", state.clone())];
        if matches!(id, "04" | "07") {
            for (page, tab) in [
                ("-jobs", InspectorTab::Jobs),
                ("-usage", InspectorTab::Budget),
                ("-system", InspectorTab::Gates),
                ("-all", InspectorTab::Gates),
            ] {
                let mut view = state.clone();
                view.select_tab(tab);
                view.show_all_checks = page == "-all";
                pages.push((page, view));
            }
        }
        let details = matches!(id, "03" | "04" | "07" | "09");
        for (page, mut state) in pages {
            for (w, h) in [
                (64, 16),
                (80, 24),
                (88, 22),
                (108, 26),
                (110, 15),
                (120, 36),
                (160, 48),
            ] {
                for profile in ThemeProfile::ALL {
                    for suffix in ["", "-info"] {
                        state.show_diagnostics = !suffix.is_empty();
                        if state.show_diagnostics && !details {
                            continue;
                        }
                        let mut term = Terminal::new(TestBackend::new(w, h))?;
                        term.draw(|f| draw(f, &state, &Theme::new(profile, ascii)))?;
                        let frame = buffer_to_html_preview(name, term.backend().buffer(), profile);
                        frames.push_str(&format!(
                            r#"<template id="{id}-{w}-{}{page}{suffix}">{frame}</template>"#,
                            profile.as_str()
                        ));
                    }
                }
            }
        }
    }
    std::fs::write(
        path,
        include_str!("gallery.html").replace("<!-- frames -->", &frames),
    )?;
    Ok(())
}

/// Export 10 representative Orbit frames into a crisp, self-contained HTML review sheet.
/// When `theme_override` is `Some`, all 10 frames render with that theme for full dark/light parity.
fn export_tui_review_sheet(
    path: &Path,
    ascii: bool,
    theme_override: Option<ThemeName>,
) -> Result<(), Box<dyn std::error::Error>> {
    type ReviewSpec = (
        &'static str,
        Option<InspectorTab>,
        Option<InspectorTab>,
        u16,
        u16,
        ThemeName,
        &'static str,
    );
    let specs: [ReviewSpec; 10] = [
        (
            "04",
            Some(InspectorTab::Overview),
            None,
            120,
            36,
            ThemeName::TokyoNight,
            "1. Home — Two Active Lanes (Both Devices Busy)",
        ),
        (
            "07",
            Some(InspectorTab::Overview),
            None,
            120,
            36,
            ThemeName::TokyoNight,
            "2. Home — Stop Requested (Hold Alert)",
        ),
        (
            "05",
            Some(InspectorTab::Jobs),
            None,
            120,
            36,
            ThemeName::TokyoNight,
            "3. Jobs — Over-Limit 110% & Socket Violation (Blocked Emergency)",
        ),
        (
            "04",
            Some(InspectorTab::Jobs),
            None,
            120,
            36,
            ThemeName::TokyoNight,
            "4. Jobs — Rate Ceiling & Aligned GPU Comparison",
        ),
        (
            "04",
            Some(InspectorTab::Budget),
            None,
            120,
            36,
            ThemeName::TokyoNight,
            "5. Usage — Balance Gauge, Cloud/Video Arcs & Projects",
        ),
        (
            "03",
            Some(InspectorTab::Gates),
            None,
            120,
            36,
            ThemeName::TokyoNight,
            "6. System — Blocked Gate Check & Local Diagnostics",
        ),
        (
            "02",
            Some(InspectorTab::Overview),
            None,
            120,
            36,
            ThemeName::TokyoNight,
            "7. Home — Idle Ready Home & Device Rate Reference",
        ),
        (
            "07",
            Some(InspectorTab::Overview),
            None,
            88,
            22,
            ThemeName::TokyoNight,
            "8. Home Compact — Responsive Narrow Split",
        ),
        (
            "07",
            Some(InspectorTab::Overview),
            Some(InspectorTab::Budget),
            88,
            22,
            ThemeName::TokyoNight,
            "9. Home Zoomed Budget — Safety Headline Preserved While Zoomed",
        ),
        (
            "10",
            None,
            None,
            64,
            12,
            ThemeName::TokyoNight,
            "10. Emergency Stop Confirmation — Minimum-Size Full-ID Modal",
        ),
    ];

    let mut sections = String::new();
    for (fixture_id, tab, zoom, w, h, default_theme, base_caption) in specs {
        let theme_name = theme_override.unwrap_or(default_theme);
        let caption = format!("{base_caption} ({})", theme_name.label());
        let mut state = ultra_tui::fixtures::demo(fixture_id).ok_or("Unknown review fixture")?;
        if let Some(tab) = tab {
            state.select_tab(tab);
        }
        if let Some(panel) = zoom {
            for _ in 0..4 {
                if state.zoomed() == Some(panel) {
                    break;
                }
                if state.zoomed().is_none() {
                    let _ = handle_key_event(
                        &mut state,
                        crossterm::event::KeyEvent::new(
                            KeyCode::Char('j'),
                            crossterm::event::KeyModifiers::NONE,
                        ),
                    );
                }
                if state.zoomed().is_none()
                    && handle_key_event(
                        &mut state,
                        crossterm::event::KeyEvent::new(
                            KeyCode::Char('z'),
                            crossterm::event::KeyModifiers::NONE,
                        ),
                    ) == UiAction::None
                    && state.zoomed() == Some(panel)
                {
                    break;
                }
                if state.zoomed().is_some() {
                    break;
                }
            }
            if state.zoomed() != Some(panel) {
                for _ in 0..4 {
                    let _ = handle_key_event(
                        &mut state,
                        crossterm::event::KeyEvent::new(
                            KeyCode::Char('j'),
                            crossterm::event::KeyModifiers::NONE,
                        ),
                    );
                    if state.zoomed() == Some(panel) {
                        break;
                    }
                }
            }
        }
        let theme = Theme::from_name(theme_name, ascii);
        let mut term = Terminal::new(TestBackend::new(w, h))?;
        term.draw(|f| draw(f, &state, &theme))?;
        let pre = buffer_to_html_preview(&caption, term.backend().buffer(), theme.profile);
        sections.push_str(&format!(
            r#"<section><header><h2>{caption}</h2><span>Fixture {fixture_id} &middot; {w}&times;{h} &middot; {}</span></header>{pre}</section>"#,
            theme_name.label()
        ));
    }

    let theme_summary = theme_override.map_or_else(
        || "Tokyo Night default suite".to_owned(),
        |t| format!("{} full-suite export", t.label()),
    );
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Ultra Cockpit · Orbit Visual Review</title>
<style>
:root {{ color-scheme: light dark; font: 13px/1.4 var(--font-sans, system-ui, -apple-system, sans-serif); font-variant-numeric: tabular-nums; }}
body {{ margin: 0 auto; max-width: 1120px; padding: 16px 20px 28px; background: Canvas; color: CanvasText; }}
h1 {{ font-size: 16px; font-weight: 600; margin: 0 0 4px; }}
p.meta {{ margin: 0 0 14px; font-size: 12px; color: GrayText; }}
section {{ margin: 0 0 18px; padding-top: 10px; border-top: 1px solid color-mix(in srgb, CanvasText 16%, transparent); }}
section header {{ display: flex; justify-content: space-between; align-items: baseline; gap: 12px; margin-bottom: 6px; }}
h2 {{ font-size: 13px; font-weight: 600; margin: 0; }}
section header span {{ font-size: 11px; color: GrayText; }}
pre {{ margin: 0; padding: 6px 8px; font: 11.5px/1.22 "Hack Nerd Font Mono", "Maple Mono NF", ui-monospace, SFMono-Regular, Menlo, monospace; width: max-content; max-width: 100%; overflow-x: auto; direction: ltr; unicode-bidi: isolate; font-variant-ligatures: none; }}
</style>
</head>
<body>
<h1>Ultra Cockpit &middot; Orbit TUI Visual Review</h1>
<p class="meta">10 deterministic Ratatui TestBackend frames &middot; rounded panel mosaic, Braille arc gauges, track meters, {theme_summary}.</p>
{sections}
</body>
</html>
"#
    );
    std::fs::write(path, html)?;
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
        "Rate: {} / {} mCU/h  |  Outbox: {} pending  |  Settlement: {}",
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
            "No balance on record".into()
        },
        snap.allowances.colab_floor_mcu.format_cu_short(),
        snap.allowances.gcp_spent_uusd.format_usd(),
        snap.allowances.gcp_active_cap_uusd.format_usd(),
        snap.allowances.gcp_hourly_uusd.format_usd(),
    );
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

fn export_live_tui_html(
    path: &Path,
    base_state: AppState,
    ascii: bool,
    theme_override: Option<ThemeName>,
) -> Result<(), Box<dyn std::error::Error>> {
    let theme_name = theme_override.unwrap_or(ThemeName::TokyoNight);
    let theme = Theme::from_name(theme_name, ascii);
    let mode_tag = if base_state.offline_ro {
        "Read-only snapshot (--offline-ro)"
    } else {
        "Live daemon snapshot (IPC)"
    };
    let tabs = [
        (InspectorTab::Overview, "1. Live Home (Orbit Mosaic)"),
        (InspectorTab::Budget, "2. Live Usage & Allowances"),
        (InspectorTab::Gates, "3. Live System & Local Service"),
        (InspectorTab::Doctor, "4. Live Mac & Loopback Matrix"),
    ];
    let mut sections = String::new();
    for (tab, caption) in tabs {
        let mut st = base_state.clone();
        st.select_tab(tab);
        let mut term = Terminal::new(TestBackend::new(120, 36))?;
        term.draw(|f| draw(f, &st, &theme))?;
        let pre = buffer_to_html_preview(caption, term.backend().buffer(), theme.profile);
        sections.push_str(&format!(
            r#"<section><header><h2>{caption}</h2><span>120&times;36 &middot; {} &middot; {}</span></header>{pre}</section>"#,
            theme_name.label(),
            mode_tag
        ));
    }
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Ultra Cockpit · Live Telemetry Frames</title>
<style>
:root {{ color-scheme: light dark; font: 13px/1.4 var(--font-sans, system-ui, -apple-system, sans-serif); font-variant-numeric: tabular-nums; }}
body {{ margin: 0 auto; max-width: 1120px; padding: 16px 20px 28px; background: Canvas; color: CanvasText; }}
h1 {{ font-size: 16px; font-weight: 600; margin: 0 0 4px; }}
p.meta {{ margin: 0 0 14px; font-size: 12px; color: GrayText; }}
section {{ margin: 0 0 18px; padding-top: 10px; border-top: 1px solid color-mix(in srgb, CanvasText 16%, transparent); }}
section header {{ display: flex; justify-content: space-between; align-items: baseline; gap: 12px; margin-bottom: 6px; }}
h2 {{ font-size: 13px; font-weight: 600; margin: 0; }}
section header span {{ font-size: 11px; color: GrayText; }}
pre {{ margin: 0; padding: 6px 8px; font: 11.5px/1.22 "Hack Nerd Font Mono", "Maple Mono NF", ui-monospace, SFMono-Regular, Menlo, monospace; width: max-content; max-width: 100%; overflow-x: auto; direction: ltr; unicode-bidi: isolate; font-variant-ligatures: none; }}
</style>
</head>
<body>
<h1>Ultra Cockpit &middot; Real Host &amp; Cloud Telemetry</h1>
<p class="meta">Captured from live {mode_tag} &middot; {theme} theme.</p>
{sections}
</body>
</html>
"#,
        theme = theme_name.label()
    );
    std::fs::write(path, html)?;
    Ok(())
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
        "Rate: {} / {} mCU/h  |  Active lanes: {}  |  Outbox: {} pending  |  Socket: {:?}  |  Reconcile: {}",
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
            "No balance on record".into()
        },
        floor_cu,
        spent,
        hourly
    );
}

fn local_search_fallback(snap: &CockpitSnapshot, query: &str, limit: usize) -> Vec<SearchHitView> {
    let rag_path = std::env::var_os("ULTRA_RAG_DB_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| default_state_dir().join("rag.db"));
    let mut hits = search_rag_db(&rag_path, query, limit);
    let needle = query.trim().to_ascii_lowercase();
    if hits.len() < limit {
        for g in &snap.gates {
            if hits.len() >= limit {
                break;
            }
            if needle.is_empty()
                || g.gate_id.to_ascii_lowercase().contains(&needle)
                || g.evidence_summary.to_ascii_lowercase().contains(&needle)
                || g.detail.to_ascii_lowercase().contains(&needle)
            {
                hits.push(SearchHitView {
                    hit_id: format!("gate:{}", g.gate_id),
                    source_repo: "cockpit-gates".into(),
                    title: format!("{} · {}", g.gate_id, g.evidence_summary),
                    snippet: g.detail.clone(),
                    rrf_score: 0.9,
                    tier: DataTier::T1Workspace,
                    provenance: Provenance::NONE,
                });
            }
        }
        for b in &snap.bench_receipts {
            if hits.len() >= limit {
                break;
            }
            if needle.is_empty()
                || b.experiment.to_ascii_lowercase().contains(&needle)
                || b.model_rev.to_ascii_lowercase().contains(&needle)
            {
                hits.push(SearchHitView {
                    hit_id: format!("bench:{}", b.receipt_id),
                    source_repo: "cockpit-bench".into(),
                    title: format!("{} ({})", b.experiment, b.model_rev),
                    snippet: format!(
                        "KL {:.4} · PPL {:+.3}% · T4 {}/{}",
                        b.kl_divergence, b.ppl_delta_pct, b.tier4_passed, b.tier4_total
                    ),
                    rrf_score: 0.85,
                    tier: DataTier::T1Workspace,
                    provenance: Provenance::NONE,
                });
            }
        }
        for e in &snap.recent_events {
            if hits.len() >= limit {
                break;
            }
            if needle.is_empty() || e.summary.to_ascii_lowercase().contains(&needle) {
                hits.push(SearchHitView {
                    hit_id: format!("event:{}", e.event_id),
                    source_repo: "cockpit-audit".into(),
                    title: e.summary.clone(),
                    snippet: format!("Event #{} ({})", e.event_id, e.severity),
                    rrf_score: 0.8,
                    tier: DataTier::T1Workspace,
                    provenance: Provenance::NONE,
                });
            }
        }
    }
    hits
}

enum Update {
    Snapshot(Result<Box<CockpitSnapshot>, String>),
    Doctor(ultra_contract::DoctorReport),
    Disconnected,
    SearchResults(Vec<SearchHitView>),
    Stop(bool),
}

fn spawn_push_subscriber(
    sock: PathBuf,
    tx: mpsc::Sender<Update>,
    stop_flag: Arc<AtomicBool>,
    last_seq: Arc<AtomicU64>,
) {
    std::thread::Builder::new()
        .name("ultra-tui-sub".into())
        .spawn(move || {
            let mut backoff_ms = 250u64;
            while !stop_flag.load(Ordering::Relaxed) {
                match UnixStream::connect(&sock) {
                    Ok(mut stream) => {
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
                        let env = IpcEnvelope {
                            protocol_version: PROTOCOL_VERSION,
                            idempotency_key: format!("sub-{}", Uuid::new_v4()),
                            caller: "ultra-tui".into(),
                            request: IpcRequest::Subscribe {
                                since_seq: last_seq.load(Ordering::Relaxed),
                            },
                        };
                        let Ok(frame) = encode_postcard_frame(&env) else {
                            break;
                        };
                        if stream.write_all(&frame).is_err() || stream.flush().is_err() {
                            let _ = tx.send(Update::Disconnected);
                        } else {
                            backoff_ms = 250;
                            loop {
                                if stop_flag.load(Ordering::Relaxed) {
                                    return;
                                }
                                let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
                                match read_ipc_frame(&mut stream, Some(&stop_flag)) {
                                    Ok(IpcResponse {
                                        ok: true,
                                        payload: IpcPayload::Snapshot(s),
                                        ..
                                    }) => {
                                        last_seq.store(s.snapshot_seq, Ordering::Relaxed);
                                        if tx
                                            .send(Update::Snapshot(Ok(Box::new(
                                                Arc::unwrap_or_clone(s),
                                            ))))
                                            .is_err()
                                        {
                                            return;
                                        }
                                    }
                                    Ok(IpcResponse {
                                        ok: false,
                                        payload: IpcPayload::Error { message, .. },
                                        ..
                                    }) => {
                                        let _ = tx.send(Update::Snapshot(Err(message)));
                                        break;
                                    }
                                    Ok(_) => {}
                                    Err(e) if e == "stopped" => return,
                                    Err(_) => {
                                        let _ = tx.send(Update::Disconnected);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Update::Snapshot(Err(format!(
                            "cannot connect to ultra-daemon at {}: {e}",
                            sock.display()
                        ))));
                    }
                }
                let mut slept = 0u64;
                while slept < backoff_ms && !stop_flag.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                    slept += 50;
                }
                backoff_ms = (backoff_ms * 2).min(1_000);
            }
        })
        .ok();
}

fn check_mac(tx: &std::sync::mpsc::Sender<Update>) {
    let tx = tx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(Update::Doctor(run_host_doctor()));
    });
}

struct RestoreTerminal;
impl Drop for RestoreTerminal {
    fn drop(&mut self) {
        let _ = execute!(
            std::io::stdout(),
            DisableBracketedPaste,
            LeaveAlternateScreen,
            crossterm::cursor::Show
        );
        let _ = disable_raw_mode();
    }
}

fn run_interactive_tui(
    mut session: Option<AppState>,
    theme: Theme,
    width: Option<u16>,
    sock: &Path,
    db: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    enable_raw_mode()?;
    let _restore = RestoreTerminal;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)?;
    // Crossterm installs the resize signal handler on the first poll. Arm it
    // before the first frame so an immediate resize cannot lose SIGWINCH.
    let _ = event::poll(Duration::ZERO)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;
    let (tx, rx) = mpsc::channel();
    let offline_ro = session.as_ref().is_some_and(|s| s.offline_ro);
    let live = session.is_none();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let last_seq = Arc::new(AtomicU64::new(0));
    let mut first_read = live;
    let mut dirty = !live;
    let connecting_at = Instant::now() + Duration::from_millis(150);
    let mut fetching = live;
    let mut checking = false;
    let mut local_report = None;
    let mut refresh = false;
    let mut armed = None;
    let mut controls_visible = false;

    if live {
        spawn_push_subscriber(
            sock.to_owned(),
            tx.clone(),
            stop_flag.clone(),
            last_seq.clone(),
        );
    }

    loop {
        for update in rx.try_iter() {
            match update {
                Update::Snapshot(result) => {
                    fetching = false;
                    first_read = false;
                    match (session.as_mut(), result) {
                        (None, Ok(snap)) => session = Some(AppState::new(*snap)),
                        (None, Err(_)) => {
                            if !checking && local_report.is_none() {
                                checking = true;
                                check_mac(&tx);
                            }
                        }
                        (Some(state), Ok(snap)) => {
                            state.apply_snapshot(*snap);
                            state.disconnected = false;
                            state.status_notice = None;
                        }
                        (Some(state), Err(_)) => {
                            state.disconnected = true;
                            state.status_notice = Some("Refresh failed".into());
                        }
                    }
                }
                Update::Doctor(report) => {
                    checking = false;
                    if let Some(state) = &mut session {
                        if report.checked_wall_s >= state.snapshot.doctor.checked_wall_s {
                            state.snapshot.doctor = report;
                        }
                    } else {
                        local_report = Some(report);
                    }
                }
                Update::Disconnected => {
                    fetching = false;
                    if let Some(state) = &mut session {
                        state.disconnected = true;
                        state.status_notice = Some("Daemon disconnected — reconnecting".into());
                    }
                }
                Update::SearchResults(hits) => {
                    if let Some(state) = &mut session {
                        state.snapshot.search_results = hits;
                    }
                }
                Update::Stop(ok) => {
                    let Some(state) = &mut session else { continue };
                    state.kill_flow = if ok {
                        KillFlowState::Outcome {
                            outcome: KillOutcome::StopRequested,
                            detail: "Stop request recorded.".into(),
                        }
                    } else {
                        KillFlowState::Outcome {
                            outcome: KillOutcome::RuntimeStatusUnknown,
                            detail: "Stop unconfirmed. Check the jobs.".into(),
                        }
                    };
                    if live {
                        let (tx, sock, db) = (tx.clone(), sock.to_owned(), db.to_owned());
                        std::thread::spawn(move || {
                            let _ = tx.send(Update::Snapshot(
                                fetch_snapshot(&sock, &db, false).map(Box::new),
                            ));
                        });
                    } else {
                        refresh = true;
                    }
                }
            }
            dirty = true;
        }
        if !live && !fetching && refresh {
            fetching = true;
            refresh = false;
            let (tx, sock, db) = (tx.clone(), sock.to_owned(), db.to_owned());
            std::thread::spawn(move || {
                let _ = tx.send(Update::Snapshot(
                    fetch_snapshot(&sock, &db, offline_ro).map(Box::new),
                ));
            });
        }
        if first_read && Instant::now() >= connecting_at {
            dirty = true;
            first_read = false;
        }
        let Some(state) = session.as_mut() else {
            if dirty {
                terminal.draw(|f| {
                    ultra_tui::widgets::draw_no_record(
                        f,
                        &theme,
                        fetching && !checking && local_report.is_none(),
                        local_report.as_ref(),
                        width,
                    )
                })?;
                dirty = false;
            }
            if event::poll(Duration::from_millis(if fetching { 10 } else { 200 }))? {
                match event::read()? {
                    Event::Resize(_, _) => dirty = true,
                    Event::Key(k) if k.kind == event::KeyEventKind::Press => match k.code {
                        KeyCode::Char('q') => break,
                        KeyCode::Char('c')
                            if k.modifiers.contains(event::KeyModifiers::CONTROL) =>
                        {
                            break;
                        }
                        KeyCode::Char('d') if !checking => {
                            checking = true;
                            check_mac(&tx);
                        }
                        KeyCode::Char('r') if !fetching => {
                            refresh = true;
                            dirty = true;
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
            continue;
        };
        if state.disconnected && matches!(state.kill_flow, KillFlowState::ConfirmTarget(_)) {
            state.kill_flow = KillFlowState::Invalidated {
                reason: "Lost the connection".into(),
            };
            dirty = true;
        }
        if dirty {
            let area = terminal
                .draw(|f| ultra_tui::widgets::draw_with_width(f, state, &theme, width))?
                .area;
            controls_visible = layout::fits(area.width, area.height);
            if controls_visible && matches!(state.kill_flow, KillFlowState::ConfirmTarget(_)) {
                armed.get_or_insert_with(Instant::now);
            } else {
                armed = None;
            }
            dirty = false;
        }
        let busy =
            fetching || checking || matches!(state.kill_flow, KillFlowState::RequestSent { .. });
        if !event::poll(Duration::from_millis(if busy { 10 } else { 200 }))? {
            continue;
        }
        let key = match event::read()? {
            Event::Resize(_, _) => {
                dirty = true;
                armed = None;
                continue;
            }
            Event::Key(k) => k,
            // Never interpret a bracketed paste as a command.
            _ => continue,
        };
        // Never send commands from controls that the operator cannot see.
        if !controls_visible {
            if key.code == KeyCode::Char('q')
                || (key.code == KeyCode::Char('c')
                    && key.modifiers.contains(event::KeyModifiers::CONTROL))
            {
                break;
            }
            continue;
        }
        if key.code == KeyCode::Enter && matches!(state.kill_flow, KillFlowState::ConfirmTarget(_))
        {
            let size = terminal.size()?;
            if !layout::fits(size.width, size.height) {
                state.kill_flow = KillFlowState::Invalidated {
                    reason: "Enlarge the terminal and review the jobs again.".into(),
                };
                dirty = true;
                continue;
            }
            // A queued K + Return cannot confirm before the operator sees the targets.
            if armed.is_none_or(|when| when.elapsed() < Duration::from_millis(150)) {
                continue;
            }
        }
        // `T` cycles from the launch palette, not from the default.
        state.theme_override.get_or_insert(theme.name);
        match handle_key_event(state, key) {
            UiAction::Quit => break,
            UiAction::RefreshSnapshot => {
                if state.demo {
                    state.status_notice = Some("Demo data".into());
                } else if live {
                    fetching = true;
                    let (tx, sock, db) = (tx.clone(), sock.to_owned(), db.to_owned());
                    std::thread::spawn(move || {
                        let _ = tx.send(Update::Snapshot(
                            fetch_snapshot(&sock, &db, false).map(Box::new),
                        ));
                    });
                } else {
                    refresh = true;
                }
            }
            UiAction::RunDoctor if !state.demo && !checking => {
                checking = true;
                if live {
                    let (tx, sock) = (tx.clone(), sock.to_owned());
                    std::thread::spawn(move || {
                        let _ = send_ipc(&sock, IpcRequest::SyncTelemetry);
                        if let Ok(IpcResponse {
                            ok: true,
                            payload: IpcPayload::Snapshot(snap),
                            ..
                        }) = send_ipc(&sock, IpcRequest::RunDoctor)
                        {
                            let owned = Arc::unwrap_or_clone(snap);
                            let _ = tx.send(Update::Doctor(owned.doctor.clone()));
                            let _ = tx.send(Update::Snapshot(Ok(Box::new(owned))));
                        } else {
                            let _ = tx.send(Update::Doctor(run_host_doctor()));
                        }
                    });
                } else {
                    check_mac(&tx);
                }
            }
            UiAction::DispatchEmergencyStop { lease_ids, reason }
                if live && !lease_ids.is_empty() =>
            {
                let (tx, sock) = (tx.clone(), sock.to_owned());
                std::thread::spawn(move || {
                    let response = send_ipc(
                        &sock,
                        IpcRequest::StopTargets {
                            lease_ids: lease_ids.clone(),
                            reason,
                        },
                    );
                    let ok = matches!(
                        response,
                        Ok(IpcResponse {
                            ok: true,
                            payload: IpcPayload::StopAccepted {
                                outcome: KillOutcome::StopRequested, affected_lease_ids, ..
                            }, ..
                        }) if affected_lease_ids.len() == lease_ids.len()
                            && lease_ids.iter().all(|id| affected_lease_ids.contains(id))
                    );
                    let _ = tx.send(Update::Stop(ok));
                });
            }
            UiAction::DispatchEmergencyStop { .. } => {
                state.kill_flow = KillFlowState::Invalidated {
                    reason: "Read only. No command sent.".into(),
                };
            }
            UiAction::SubmitSearch(q) => {
                state.snapshot.search_query = q.clone();
                if q.trim().is_empty() {
                    state.snapshot.search_results.clear();
                } else {
                    let (tx, sock, snap_clone) =
                        (tx.clone(), sock.to_owned(), state.snapshot.clone());
                    std::thread::spawn(move || {
                        let hits = if live {
                            match send_ipc(
                                &sock,
                                IpcRequest::Search {
                                    query: q.clone(),
                                    limit: 25,
                                },
                            ) {
                                Ok(IpcResponse {
                                    ok: true,
                                    payload: IpcPayload::SearchResults(hits),
                                    ..
                                }) => hits,
                                _ => local_search_fallback(&snap_clone, &q, 25),
                            }
                        } else {
                            local_search_fallback(&snap_clone, &q, 25)
                        };
                        let _ = tx.send(Update::SearchResults(hits));
                    });
                }
            }
            _ => {}
        }
        dirty = true;
    }
    stop_flag.store(true, Ordering::Relaxed);
    Ok(())
}
