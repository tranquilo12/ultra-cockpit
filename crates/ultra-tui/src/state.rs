//! Pure UI state, stable-ID selection tracking, and explicit kill-switch state machine.

use ultra_contract::{AdmissionBannerState, CockpitSnapshot, KillOutcome, SocketEvidenceState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InspectorTab {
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
            Self::Budget => 1,
            Self::Gates => 2,
            Self::Bench => 3,
            Self::Doctor => 4,
            Self::Search => 5,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Budget => "Budget",
            Self::Gates => "Gates",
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
    pub active_tab: InspectorTab,
    /// Stable identifier of the selected row in the active inspector tab.
    pub selected_id: Option<String>,
    pub search_input_active: bool,
    pub search_buffer: String,
    pub kill_flow: KillFlowState,
    pub show_diagnostics: bool,
    pub status_notice: Option<String>,
}

impl AppState {
    pub fn new(snapshot: CockpitSnapshot) -> Self {
        let mut s = Self {
            snapshot,
            demo: false,
            disconnected: false,
            active_tab: InspectorTab::Gates,
            selected_id: None,
            search_input_active: false,
            search_buffer: String::new(),
            kill_flow: KillFlowState::Normal,
            show_diagnostics: false,
            status_notice: None,
        };
        s.ensure_valid_selection();
        s
    }

    pub fn admission(&self) -> (AdmissionBannerState, &str) {
        let s = &self.snapshot;
        if self.disconnected || !s.daemon_connected {
            return (AdmissionBannerState::Blocked, "Daemon offline. Reconnect.");
        }
        if s.admission_state == AdmissionBannerState::Allow {
            if s.ledger_age_s > ultra_domain::AdmissionPolicy::default().max_balance_age_s.0 {
                return (AdmissionBannerState::Hold, "Refresh the stale balance.");
            }
            if s.reconciliation_pending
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
                    l.accelerator.short_name(),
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
            InspectorTab::Search => self
                .snapshot
                .search_results
                .iter()
                .map(|h| h.hit_id.clone())
                .collect(),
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

    pub fn select_tab(&mut self, tab: InspectorTab) {
        self.active_tab = tab;
        self.selected_id = None;
        self.ensure_valid_selection();
    }
}
