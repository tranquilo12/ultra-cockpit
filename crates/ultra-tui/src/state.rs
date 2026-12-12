//! Pure UI state, stable-ID selection tracking, and explicit kill-switch state machine.

use ultra_contract::{AdmissionBannerState, CockpitSnapshot, KillOutcome, SocketEvidenceState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InspectorTab {
    Overview,
    Preview,
    History,
    Budget,
    Gates,
    Bench,
    Doctor,
    Search,
}

impl InspectorTab {
    pub const ALL: [Self; 5] = [
        Self::Budget,
        Self::Gates,
        Self::Bench,
        Self::Doctor,
        Self::Search,
    ];

    pub const fn number(self) -> u8 {
        match self {
            Self::Overview => 0,
            Self::Preview => 6,
            Self::History => 7,
            Self::Budget => 1,
            Self::Gates => 2,
            Self::Bench => 3,
            Self::Doctor => 4,
            Self::Search => 5,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Preview => "GPU preview",
            Self::History => "History",
            Self::Budget => "Budget",
            Self::Gates => "Checks",
            Self::Bench => "Bench",
            Self::Doctor => "Doctor",
            Self::Search => "Search",
        }
    }
}

/// Frozen snapshot of the exact lanes/jobs targeted when the operator presses `K`.
/// If active leases change before confirmation, the modal automatically invalidates!
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenKillTarget {
    pub lease_ids: Vec<String>,
    pub summary_lines: Vec<String>,
    pub target_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KillFlowState {
    Normal,
    ConfirmTarget(FrozenKillTarget),
    Invalidated {
        reason: String,
    },
    RequestSent {
        target_count: usize,
    },
    Outcome {
        outcome: KillOutcome,
        detail: String,
    },
}

#[derive(Debug, Clone)]
pub struct AppState {
    pub snapshot: CockpitSnapshot,
    pub demo: bool,
    pub disconnected: bool,
    /// The operator explicitly selected the local ledger with --offline-ro.
    pub offline_ro: bool,
    pub active_tab: InspectorTab,
    /// Stable identifier of the selected row in the active inspector tab.
    pub selected_id: Option<String>,
    pub search_input_active: bool,
    pub search_buffer: String,
    pub query: String,
    prior: Option<(InspectorTab, Option<String>)>,
    pub wake: Option<WakeReport>,
    pub kill_flow: KillFlowState,
    pub show_diagnostics: bool,
    pub status_notice: Option<String>,
}

impl AppState {
    pub fn new(snapshot: CockpitSnapshot) -> Self {
        let mut s = Self {
            wake: WakeReport::from_snapshot(&snapshot),
            snapshot,
            demo: false,
            disconnected: false,
            offline_ro: false,
            active_tab: InspectorTab::Overview,
            selected_id: None,
            search_input_active: false,
            search_buffer: String::new(),
            query: String::new(),
            prior: None,
            kill_flow: KillFlowState::Normal,
            show_diagnostics: false,
            status_notice: None,
        };
        s.ensure_valid_selection();
        s
    }

    pub fn offline(&self) -> bool {
        self.offline_ro || self.disconnected || !self.snapshot.daemon_connected
    }

    pub fn missing_release(&self) -> bool {
        self.snapshot
            .active_leases
            .iter()
            .any(|l| !l.state.potentially_burning() && l.release_confirmed_wall_s.is_none())
    }

    pub fn admission(&self) -> (AdmissionBannerState, &str) {
        let s = &self.snapshot;
        if self.offline() {
            return (AdmissionBannerState::Blocked, "Daemon offline. Reconnect.");
        }
        if self.missing_release() {
            return (AdmissionBannerState::Hold, "Missing provider release time");
        }
        if s.admission_state == AdmissionBannerState::Allow {
            if s.combined_rate_mcu_h > s.max_combined_rate_mcu_h
                || s.allowances.colab_available_mcu <= s.allowances.colab_floor_mcu
            {
                return (
                    AdmissionBannerState::Blocked,
                    "Check the rate and reserve floor.",
                );
            }
            if s.ledger_age_s > ultra_domain::AdmissionPolicy::default().max_balance_age_s.0 {
                return (AdmissionBannerState::Hold, "Refresh the stale balance.");
            }
            if s.settlement.awaiting_balance_refresh
                || s.settlement.cooldown_remaining_s.is_some()
                || s.reconciliation_pending
                || s.active_leases
                    .iter()
                    .any(|l| l.state.blocks_new_admission())
            {
                return (AdmissionBannerState::Hold, "Check the provider status.");
            }
            if s.colab_socket_evidence != SocketEvidenceState::Pass
                || s.gates.len() != 12
                || s.gates
                    .iter()
                    .any(|g| g.status != ultra_contract::GateStatus::Pass)
            {
                return (
                    AdmissionBannerState::Blocked,
                    "Check the gates and socket status.",
                );
            }
        }
        (s.admission_state, &s.admission_reason)
    }

    pub fn is_emergency_active(&self) -> bool {
        self.admission().0 == AdmissionBannerState::Blocked
            || self.snapshot.colab_socket_evidence == SocketEvidenceState::Violation
            || matches!(
                self.kill_flow,
                KillFlowState::ConfirmTarget(_) | KillFlowState::RequestSent { .. }
            )
    }

    /// Replace snapshot while preserving selection by stable identifier AND checking
    /// whether a pending kill confirmation target changed out from under the operator.
    pub fn apply_snapshot(&mut self, next: CockpitSnapshot) {
        let next_fp = Self::compute_target_fingerprint(&next);
        if let KillFlowState::ConfirmTarget(ref frozen) = self.kill_flow
            && frozen.target_fingerprint != next_fp
        {
            self.kill_flow = KillFlowState::Invalidated {
                reason: "Active lease set changed during confirmation; press K to re-target."
                    .to_string(),
            };
        }
        self.disconnected = false;
        if !next.daemon_connected && matches!(self.kill_flow, KillFlowState::ConfirmTarget(_)) {
            self.kill_flow = KillFlowState::Invalidated {
                reason: "Lost the connection".into(),
            };
        }
        if let Some(report) = WakeReport::from_snapshot(&next) {
            self.wake = Some(report);
        }
        self.snapshot = next;
        self.ensure_valid_selection();
    }

    pub fn compute_target_fingerprint(snap: &CockpitSnapshot) -> String {
        let mut parts: Vec<String> = snap
            .active_leases
            .iter()
            .filter(|l| l.state.potentially_burning())
            .map(|l| {
                format!(
                    "{}:{}:{}",
                    l.lease_id,
                    l.accelerator.short_name(),
                    l.state.as_str()
                )
            })
            .collect();
        parts.sort();
        parts.join("|")
    }

    pub fn build_frozen_kill_target(&self) -> FrozenKillTarget {
        let mut lease_ids = Vec::new();
        let mut summary_lines = Vec::new();
        for l in &self.snapshot.active_leases {
            if l.state.potentially_burning() {
                lease_ids.push(l.lease_id.clone());
                summary_lines.push(format!(
                    "{}  {}  {}  {}  {} mCU/h  {}",
                    l.lease_id,
                    l.lane.as_str(),
                    l.accelerator.short_name().trim_start_matches("TPU "),
                    l.state.short_label(),
                    l.rate_max_mcu_h.0,
                    l.job_label
                ));
            }
        }
        FrozenKillTarget {
            lease_ids,
            summary_lines,
            target_fingerprint: Self::compute_target_fingerprint(&self.snapshot),
        }
    }

    pub fn current_tab_ids(&self) -> Vec<String> {
        match self.active_tab {
            InspectorTab::Overview | InspectorTab::Preview => vec![],
            InspectorTab::History => self
                .snapshot
                .recent_events
                .iter()
                .map(|e| e.event_id.to_string())
                .collect(),
            InspectorTab::Budget => self
                .snapshot
                .owners
                .iter()
                .map(|o| o.owner_id.clone())
                .collect(),
            InspectorTab::Gates => self
                .snapshot
                .gates
                .iter()
                .map(|g| g.gate_id.clone())
                .collect(),
            InspectorTab::Bench => self
                .snapshot
                .bench_receipts
                .iter()
                .map(|b| b.receipt_id.clone())
                .collect(),
            InspectorTab::Doctor => self
                .snapshot
                .doctor
                .checks
                .iter()
                .map(|c| c.check_id.clone())
                .collect(),
            InspectorTab::Search => self.results().into_iter().map(|r| r.id).collect(),
        }
    }

    pub fn ensure_valid_selection(&mut self) {
        let ids = self.current_tab_ids();
        if ids.is_empty() {
            self.selected_id = None;
            return;
        }
        if let Some(ref cur) = self.selected_id
            && ids.iter().any(|id| id == cur)
        {
            return;
        }
        // On Gates tab, default to the first non-PASS gate so operators see blockers first!
        if self.active_tab == InspectorTab::Gates
            && let Some(first_issue) = self
                .snapshot
                .gates
                .iter()
                .find(|g| g.status != ultra_contract::GateStatus::Pass)
        {
            self.selected_id = Some(first_issue.gate_id.clone());
            return;
        }
        self.selected_id = ids.into_iter().next();
    }

    pub fn selected_index(&self) -> Option<usize> {
        let sel = self.selected_id.as_deref()?;
        self.current_tab_ids().iter().position(|id| id == sel)
    }

    pub fn move_selection(&mut self, delta: isize) {
        let ids = self.current_tab_ids();
        if ids.is_empty() {
            self.selected_id = None;
            return;
        }
        let cur = self.selected_index().unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, (ids.len() - 1) as isize) as usize;
        self.selected_id = Some(ids[next].clone());
    }

    pub fn back(&mut self) {
        self.search_input_active = false;
        let (tab, id) = self.prior.take().unwrap_or((InspectorTab::Overview, None));
        self.active_tab = tab;
        self.selected_id = id;
        self.ensure_valid_selection();
    }

    pub fn results(&self) -> Vec<ResultRow> {
        let mut rows = Vec::new();
        let q = if self.search_input_active {
            &self.search_buffer
        } else {
            &self.query
        };
        let needle = q.trim().to_lowercase();
        let mut add = |id: String, title: &str, source: &str, detail: &str| {
            let title = crate::sanitize_terminal_text(title);
            if needle.is_empty() || title.to_lowercase().contains(&needle) {
                rows.push(ResultRow {
                    id,
                    title,
                    source: source.into(),
                    detail: detail.into(),
                });
            }
        };
        let s = &self.snapshot;
        for h in &s.search_results {
            add(
                format!("hit:{}", h.hit_id),
                &h.title,
                &format!(
                    "{}   {}   {}",
                    h.source_repo,
                    h.tier.as_str(),
                    h.provenance.bits_i64()
                ),
                &h.snippet,
            );
        }
        for b in &s.bench_receipts {
            add(
                format!("bench:{}", b.receipt_id),
                &b.experiment,
                &b.model_rev,
                &format!(
                    "{:?}   PPL {:+.3}%   T4 {}/{}",
                    b.verdict, b.ppl_delta_pct, b.tier4_passed, b.tier4_total
                ),
            );
        }
        for g in &s.gates {
            add(
                format!("gate:{}", g.gate_id),
                &format!("{}  {}", g.gate_id, g.evidence_summary),
                g.status.as_str(),
                &g.detail,
            );
        }
        for e in &s.recent_events {
            add(
                format!("event:{}", e.event_id),
                &e.summary,
                "Audit",
                &format!("Event #{}   {}", e.event_id, e.severity),
            );
        }
        rows
    }

    pub fn select_tab(&mut self, tab: InspectorTab) {
        self.show_diagnostics = false;
        if self.active_tab != tab {
            self.prior = Some((self.active_tab, self.selected_id.clone()));
        }
        if tab == self.active_tab && tab != InspectorTab::Gates {
            self.ensure_valid_selection();
            return;
        }
        self.active_tab = tab;
        self.selected_id = None;
        self.ensure_valid_selection();
    }
}

pub struct ResultRow {
    pub id: String,
    pub title: String,
    pub source: String,
    pub detail: String,
}

/// Durable audit data, also available if the terminal opened after wake.
#[derive(Debug, Clone)]
pub struct WakeReport {
    pub time: i64,
    pub previous: String,
    pub rate: String,
}
impl WakeReport {
    fn from_snapshot(s: &CockpitSnapshot) -> Option<Self> {
        let event = s
            .recent_events
            .iter()
            .find(|e| e.summary.starts_with("Before interruption: "))?;
        let (previous, rate) = event
            .summary
            .strip_prefix("Before interruption: ")?
            .split_once(" | ")?;
        Some(Self {
            time: event.wall_s,
            previous: previous.to_string(),
            rate: rate.to_string(),
        })
    }
}
