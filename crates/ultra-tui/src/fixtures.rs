//! Eleven frozen deterministic cockpit fixtures for `TestBackend` visual regression testing
//! (11 fixtures × 3 terminal sizes × 3 theme profiles = 99 deterministic visual tests).

use ultra_contract::{
    AdmissionBannerState, AllowanceSummaryView, AuditEventView, BenchReceiptView, CockpitSnapshot,
    DoctorCheckView, DoctorReport, GateRecordView, GateStatus, LeaseView, OutboxItemView,
    OwnerBudgetView, PROTOCOL_VERSION, SearchHitView, SettlementStatusView, SocketEvidenceState,
};
use ultra_domain::{
    Accelerator, BenchVerdict, DataTier, FlowCredits, LaneKind, LeaseState, MicroUsd, MilliCu,
    Provenance, Seconds, verified_rev21_plan,
};

use crate::state::{AppState, InspectorTab, KillFlowState};

pub const FROZEN_WALL_S: i64 = 1_797_000_000;

fn base_owners() -> Vec<OwnerBudgetView> {
    verified_rev21_plan()
        .owners
        .into_iter()
        .map(|o| OwnerBudgetView {
            owner_id: o.owner_id,
            colab_used_mcu: MilliCu::ZERO,
            colab_limit_mcu: o.colab_mcu,
            gcp_used_uusd: MicroUsd::ZERO,
            gcp_limit_uusd: o.gcp_uusd,
            flow_video_used: FlowCredits(0),
            flow_video_limit: o.flow_video,
            flow_music_used: FlowCredits(0),
            flow_music_limit: o.flow_music,
        })
        .collect()
}

fn all_gates(status: GateStatus, age: &str) -> Vec<GateRecordView> {
    let specs = [
        ("G1", "Teardown"),
        ("G2", "SIGTERM"),
        ("G3", "Runtime limit"),
        ("G4", "Socket baseline"),
        ("G5", "V4 PUT lock"),
        ("G6", "signBlob 6h5m"),
        ("G7", "Live 15m token"),
        ("G8", "MCP 7 schemas"),
        ("G9", "Container zstd"),
        ("G10", "sqlite-vec vec0"),
        ("G11", "Rate sample"),
        ("G12", "HUD schema"),
    ];
    specs
        .iter()
        .enumerate()
        .map(|(i, (gid, sum))| GateRecordView {
            gate_id: (*gid).into(),
            gate_seq: (i + 1) as i64,
            status,
            evidence_summary: (*sum).into(),
            detail: if status == GateStatus::Pending {
                "No result on record.".into()
            } else {
                format!("{gid} ({sum}) verified against live runtime.")
            },
            verified_wall_s: if status == GateStatus::Pending {
                None
            } else {
                Some(FROZEN_WALL_S - 172_800)
            },
            age_label: if status == GateStatus::Pending {
                "-".into()
            } else {
                age.into()
            },
        })
        .collect()
}

fn base_doctor(loopback_ok: bool) -> DoctorReport {
    DoctorReport {
        checked_wall_s: FROZEN_WALL_S,
        all_passed: loopback_ok,
        mac_loopback_ok: loopback_ok,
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
                ok: loopback_ok,
                summary: if loopback_ok {
                    "litellm-platform bound to 127.0.0.1".into()
                } else {
                    "litellm-platform wildcard port exposed".into()
                },
                detail: "Ports 4001/15433/9090 confined to 127.0.0.1; Redis 16379 removed.".into(),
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

fn base_snapshot() -> CockpitSnapshot {
    CockpitSnapshot {
        protocol_version: PROTOCOL_VERSION,
        snapshot_seq: 42,
        captured_wall_s: FROZEN_WALL_S,
        ledger_age_s: 2,
        daemon_connected: true,
        reconciliation_pending: false,
        admission_state: AdmissionBannerState::Allow,
        admission_reason: "All 12 gates current; reserves healthy".into(),
        mac_binding_status: "Loopback only".into(),
        colab_socket_evidence: SocketEvidenceState::Pass,
        colab_socket_detail: "/proc/net/tcp clean".into(),
        active_leases: vec![],
        combined_rate_mcu_h: MilliCu::ZERO,
        max_combined_rate_mcu_h: MilliCu::MAX_COMBINED_RATE_PER_H,
        outbox_pending: vec![],
        settlement: SettlementStatusView {
            label: "Clear".into(),
            cooldown_remaining_s: None,
            awaiting_balance_refresh: false,
        },
        allowances: AllowanceSummaryView {
            colab_balance_recorded: true,
            colab_available_mcu: MilliCu(710_000),
            colab_active_cap_mcu: MilliCu(920_000),
            colab_floor_mcu: MilliCu::SOFT_FLOOR,
            colab_day83_unlocked: false,
            oldest_tranche_age_days: 42,
            gcp_spent_uusd: MicroUsd(12_400_000),
            gcp_active_cap_uusd: MicroUsd::ACTIVE_CEILING,
            gcp_hourly_uusd: MicroUsd(320_000),
            gcp_hourly_stop_uusd: MicroUsd::HOURLY_STOP_LIMIT,
            flow_video_used: FlowCredits(6_100),
            flow_video_cap: FlowCredits(9_500),
            flow_music_used: FlowCredits(15_400),
            flow_music_cap: FlowCredits(29_000),
            coding_window_label: "5h / 7d (agy 1.5.20)".into(),
            jules_deadline_note: Some("Archive Jules before 2026-12-31".into()),
        },
        owners: base_owners(),
        gates: all_gates(GateStatus::Pass, "2d"),
        bench_receipts: vec![
            BenchReceiptView {
                receipt_id: "r-v3".into(),
                model_rev: "fcc1d88".into(),
                experiment: "Turbo v3 MXFP8 L20-23".into(),
                kl_divergence: 0.0011,
                ppl_delta_pct: 0.14,
                delta_nll: 0.01,
                tier4_passed: 22,
                tier4_total: 22,
                verdict: BenchVerdict::Pass,
                created_wall_s: FROZEN_WALL_S - 3_600,
            },
            BenchReceiptView {
                receipt_id: "r-exp12".into(),
                model_rev: "c9d02830".into(),
                experiment: "Exp 12 NVFP4 L20-23".into(),
                kl_divergence: 0.0021,
                ppl_delta_pct: 0.532,
                delta_nll: 0.03,
                tier4_passed: 21,
                tier4_total: 22,
                verdict: BenchVerdict::Fail,
                created_wall_s: FROZEN_WALL_S - 7_200,
            },
        ],
        doctor: base_doctor(true),
        recent_events: vec![
            AuditEventView {
                event_id: 812,
                wall_s: FROZEN_WALL_S - 2,
                summary: "Colab balance updated to 710 CU".into(),
                severity: "INFO".into(),
            },
            AuditEventView {
                event_id: 811,
                wall_s: FROZEN_WALL_S - 300,
                summary: "Network check passed".into(),
                severity: "INFO".into(),
            },
        ],
        search_results: vec![],
        search_query: String::new(),
        diagnostics_latency_ms_tenths: 14,
        agy_quota: None,
        gcp_billing: None,
        local_services: Vec::new(),
        colab_api: None,
    }
}

type Fixture = (&'static str, fn() -> AppState);
const FIXTURES: [Fixture; 11] = [
    ("01_empty_ledger", fixture_empty_ledger),
    ("02_all_gates_current", fixture_all_gates_current),
    ("03_one_failed_gate", fixture_one_failed_gate),
    ("04_both_lanes_active", fixture_both_lanes_active),
    ("05_rate_limit_exceeded", fixture_rate_limit_exceeded),
    ("06_day83_reserve_transition", fixture_day83_transition),
    (
        "07_shutdown_awaiting_provider",
        fixture_shutdown_awaiting_provider,
    ),
    (
        "08_settlement_awaiting_balance",
        fixture_settlement_awaiting_balance,
    ),
    ("09_stale_disconnected_daemon", fixture_stale_disconnected),
    ("10_kill_confirmation", fixture_kill_confirmation),
    (
        "11_long_search_mixed_width",
        fixture_long_search_mixed_width,
    ),
];

pub fn all_eleven_fixtures() -> Vec<(&'static str, AppState)> {
    FIXTURES
        .iter()
        .map(|(name, make)| (*name, make()))
        .collect()
}

/// Construct just the selected scene. Search and confirmation keep their own screens.
pub fn demo(name: &str) -> Option<AppState> {
    let (id, make) = FIXTURES
        .iter()
        .find(|(id, _)| *id == name || &id[..2] == name)?;
    let mut state = make();
    let number = id[..2].parse().ok()?;
    if number <= 9 {
        state.select_tab(InspectorTab::Overview);
    }
    state.demo = true;
    state.demo_scene = Some(number);
    Some(state)
}

/// Keep confirmation and search out of the normal sequence of status examples.
pub fn change_scene(state: &mut AppState, forward: bool) {
    const SCENES: [usize; 9] = [2, 4, 7, 8, 3, 5, 6, 9, 1];
    let Some(n) = state.demo_scene else { return };
    let i = SCENES.iter().position(|id| *id == n).unwrap_or(0);
    let offset = if forward { 1 } else { SCENES.len() - 1 };
    let next = SCENES[(i + offset) % SCENES.len()];
    if let Some(scene) = demo(&format!("{next:02}")) {
        *state = scene;
    }
}

pub fn fixture_empty_ledger() -> AppState {
    let mut s = base_snapshot();
    s.admission_state = AdmissionBannerState::Blocked;
    s.admission_reason = "Gate G1 PENDING blocks production compute".into();
    s.colab_socket_evidence = SocketEvidenceState::Unknown;
    s.gates = all_gates(GateStatus::Pending, "-");
    s.bench_receipts.clear();
    s.recent_events.clear();
    s.allowances.colab_balance_recorded = false;
    s.allowances.colab_available_mcu = MilliCu::MONTHLY_GRANT;
    s.allowances.gcp_spent_uusd = MicroUsd::ZERO;
    s.allowances.gcp_hourly_uusd = MicroUsd::ZERO;
    s.allowances.flow_video_used = FlowCredits(0);
    s.allowances.flow_music_used = FlowCredits(0);
    AppState::new(s)
}

pub fn fixture_all_gates_current() -> AppState {
    AppState::new(base_snapshot())
}

pub fn fixture_one_failed_gate() -> AppState {
    let mut s = base_snapshot();
    s.admission_state = AdmissionBannerState::Blocked;
    s.admission_reason = "Gate G11 STALE blocks production compute".into();
    if let Some(g11) = s.gates.iter_mut().find(|g| g.gate_id == "G11") {
        g11.status = GateStatus::Stale;
        g11.age_label = "8d".into();
        g11.verified_wall_s = Some(FROZEN_WALL_S - 8 * 86_400);
        g11.detail = "G11 requires a current 10-minute empirical CU rate sample.".into();
    }
    AppState::new(s)
}

pub fn fixture_both_lanes_active() -> AppState {
    let mut s = base_snapshot();
    s.active_leases = vec![
        LeaseView {
            lease_id: "l-gpu-01".into(),
            owner_id: "TPSExperiments".into(),
            lane: LaneKind::Gpu,
            accelerator: Accelerator::G4Blackwell,
            state: LeaseState::Active,
            rate_max_mcu_h: MilliCu(12_880),
            reserved_mcu: MilliCu(16_315),
            ttl_s: Seconds(3_600),
            tail_s: Seconds(960),
            created_wall_s: FROZEN_WALL_S - 900,
            release_confirmed_wall_s: None,
            job_label: "DSpark D1-D8 judge".into(),
        },
        LeaseView {
            lease_id: "l-tpu-02".into(),
            owner_id: "abliteration-studio".into(),
            lane: LaneKind::Tpu,
            accelerator: Accelerator::TpuV5e1,
            state: LeaseState::Active,
            rate_max_mcu_h: MilliCu(3_554),
            reserved_mcu: MilliCu(4_502),
            ttl_s: Seconds(3_600),
            tail_s: Seconds(960),
            created_wall_s: FROZEN_WALL_S - 600,
            release_confirmed_wall_s: None,
            job_label: "Pallas telemetry".into(),
        },
    ];
    s.combined_rate_mcu_h = MilliCu(16_434);
    s.recent_events[1].summary = "TPU job started".into();
    s.recent_events[1].wall_s = FROZEN_WALL_S - 600;
    s.recent_events.push(AuditEventView {
        event_id: 810,
        wall_s: FROZEN_WALL_S - 900,
        summary: "GPU job started".into(),
        severity: "INFO".into(),
    });
    let mut st = AppState::new(s);
    st.select_tab(InspectorTab::Jobs);
    st
}

pub fn fixture_rate_limit_exceeded() -> AppState {
    let mut s = base_snapshot();
    s.admission_state = AdmissionBannerState::Blocked;
    s.admission_reason = "Combined rate 19,884 > 18,000 mCU/h".into();
    s.colab_socket_evidence = SocketEvidenceState::Violation;
    s.active_leases = vec![
        LeaseView {
            lease_id: "l-gpu-01".into(),
            owner_id: "TPSExperiments".into(),
            lane: LaneKind::Gpu,
            accelerator: Accelerator::G4Blackwell,
            state: LeaseState::Active,
            rate_max_mcu_h: MilliCu(12_880),
            reserved_mcu: MilliCu(32_200),
            ttl_s: Seconds(3_600),
            tail_s: Seconds(5_400),
            created_wall_s: FROZEN_WALL_S - 120,
            release_confirmed_wall_s: None,
            job_label: "DSpark burst".into(),
        },
        LeaseView {
            lease_id: "l-tpu-03".into(),
            owner_id: "abliteration-studio".into(),
            lane: LaneKind::Tpu,
            accelerator: Accelerator::TpuV6e1,
            state: LeaseState::Unknown,
            rate_max_mcu_h: MilliCu(7_004),
            reserved_mcu: MilliCu(17_510),
            ttl_s: Seconds(3_600),
            tail_s: Seconds(5_400),
            created_wall_s: FROZEN_WALL_S - 100,
            release_confirmed_wall_s: None,
            job_label: "Gemma telemetry".into(),
        },
    ];
    s.combined_rate_mcu_h = MilliCu(19_884);
    s.recent_events[0].summary = "Unexpected network connection".into();
    s.recent_events[0].severity = "CRITICAL".into();
    s.recent_events[1].summary = "Hourly limit exceeded".into();
    s.recent_events[1].wall_s = FROZEN_WALL_S - 100;
    AppState::new(s)
}

pub fn fixture_day83_transition() -> AppState {
    let mut s = base_snapshot();
    s.allowances.colab_day83_unlocked = true;
    s.allowances.oldest_tranche_age_days = 84;
    s.allowances.colab_active_cap_mcu = MilliCu(960_000);
    s.allowances.colab_floor_mcu = MilliCu::HARD_CLIFF;
    s.allowances.colab_available_mcu = MilliCu(112_000);
    s.recent_events[0].summary = "Reserve changed to 40 CU".into();
    s.admission_reason = "Day-83 FIFO tranche unlocked (960 CU active; 40 CU Hard Cliff)".into();
    AppState::new(s)
}

pub fn fixture_shutdown_awaiting_provider() -> AppState {
    let mut s = base_snapshot();
    s.admission_state = AdmissionBannerState::Hold;
    s.admission_reason = "Release confirmation pending".into();
    s.colab_socket_evidence = SocketEvidenceState::Stale;
    s.active_leases = vec![LeaseView {
        lease_id: "l-gpu-812".into(),
        owner_id: "TPSExperiments".into(),
        lane: LaneKind::Gpu,
        accelerator: Accelerator::G4Blackwell,
        state: LeaseState::StopRequested,
        rate_max_mcu_h: MilliCu(12_880),
        reserved_mcu: MilliCu(32_200),
        ttl_s: Seconds(3_600),
        tail_s: Seconds(5_400),
        created_wall_s: FROZEN_WALL_S - 1_200,
        release_confirmed_wall_s: None,
        job_label: "DSpark D1-D8 judge".into(),
    }];
    s.combined_rate_mcu_h = MilliCu(12_880);
    s.outbox_pending = vec![OutboxItemView {
        outbox_id: 91,
        lease_id: "l-gpu-812".into(),
        effect_kind: "UNASSIGN_RUNTIME".into(),
        status: "DISPATCHED".into(),
        attempts: 1,
        created_wall_s: FROZEN_WALL_S - 15,
    }];
    s.settlement = SettlementStatusView {
        label: "Await release".into(),
        cooldown_remaining_s: None,
        awaiting_balance_refresh: false,
    };
    if let Some(g11) = s.gates.iter_mut().find(|g| g.gate_id == "G11") {
        g11.status = GateStatus::Stale;
        g11.age_label = "8d".into();
        g11.verified_wall_s = Some(FROZEN_WALL_S - 8 * 86_400);
        g11.detail = "G11 requires a current rate sample. Admission remains blocked.".into();
    }
    s.recent_events = vec![
        AuditEventView {
            event_id: 812,
            wall_s: FROZEN_WALL_S - 15,
            summary: "GPU stop request recorded".into(),
            severity: "CRITICAL".into(),
        },
        AuditEventView {
            event_id: 811,
            wall_s: FROZEN_WALL_S - 40,
            summary: "GPU time limit reached".into(),
            severity: "WARN".into(),
        },
    ];
    AppState::new(s)
}

pub fn fixture_settlement_awaiting_balance() -> AppState {
    let mut s = base_snapshot();
    s.admission_state = AdmissionBannerState::Hold;
    s.admission_reason = "Settlement active (Await balance)".into();
    s.recent_events.truncate(1);
    s.recent_events[0].wall_s = FROZEN_WALL_S - 1260;
    s.recent_events[0].summary = "Colab confirmed GPU release".into();
    s.ledger_age_s = 1500;
    s.settlement = SettlementStatusView {
        label: "Await balance".into(),
        cooldown_remaining_s: Some(0),
        awaiting_balance_refresh: true,
    };
    s.active_leases = vec![LeaseView {
        lease_id: "l-gpu-810".into(),
        owner_id: "TPSExperiments".into(),
        lane: LaneKind::Gpu,
        accelerator: Accelerator::G4Blackwell,
        state: LeaseState::Settling,
        rate_max_mcu_h: MilliCu(12_880),
        reserved_mcu: MilliCu(16_315),
        ttl_s: Seconds(3_600),
        tail_s: Seconds(960),
        created_wall_s: FROZEN_WALL_S - 5_000,
        release_confirmed_wall_s: Some(FROZEN_WALL_S - 1_260),
        job_label: "DSpark settled run".into(),
    }];
    s.combined_rate_mcu_h = MilliCu::ZERO;
    AppState::new(s)
}

pub fn fixture_stale_disconnected() -> AppState {
    let mut s = base_snapshot();
    s.daemon_connected = false;
    s.ledger_age_s = 4_200;
    s.recent_events.clear();
    s.admission_state = AdmissionBannerState::Blocked;
    s.admission_reason = "Daemon offline (read-only diagnostics)".into();
    s.colab_socket_evidence = SocketEvidenceState::Stale;
    AppState::new(s)
}

pub fn fixture_kill_confirmation() -> AppState {
    let mut st = fixture_both_lanes_active();
    let frozen = st.build_frozen_kill_target();
    st.kill_flow = KillFlowState::ConfirmTarget(frozen);
    st
}

pub fn fixture_long_search_mixed_width() -> AppState {
    let mut s = base_snapshot();
    s.search_query = "NVFP4 L20-23".into();
    s.search_results = vec![
        SearchHitView {
            hit_id: "hit-1".into(),
            source_repo: "TPSExperiments-ultra-long-repository-name-check".into(),
            title: "\x1b[31mExp 12\x1b[0m NVFP4 検証 تقرير العربية \u{202E}spoof".into(),
            snippet: "NVFP4 on layers 20-23 slowed -6.13%; PPL +0.532% > 0.50%; T4 21/22.".into(),
            rrf_score: 0.942,
            tier: DataTier::T1Workspace,
            provenance: Provenance::INKLING,
        },
        SearchHitView {
            hit_id: "hit-2".into(),
            source_repo: "Parational/litellm-platform".into(),
            title: "docker-compose loopback bindings 127.0.0.1".into(),
            snippet: "Bind 4001, 15433, 9090 to 127.0.0.1 and remove Redis 16379.".into(),
            rrf_score: 0.881,
            tier: DataTier::T1Workspace,
            provenance: Provenance::NONE,
        },
    ];
    let mut st = AppState::new(s);
    st.select_tab(InspectorTab::Search);
    st
}
