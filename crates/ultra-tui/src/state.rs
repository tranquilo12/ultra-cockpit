//! Pure UI state, stable-ID selection tracking, and explicit kill-switch state machine.

use ultra_contract::{AdmissionBannerState, CockpitSnapshot, KillOutcome, SocketEvidenceState};

use crate::theme::ThemeName;
use crate::widgets::VizStyle;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InspectorTab {
    Overview,
    Jobs,
    Help,
    Preview,
    History,
    Budget,
    Gates,
    Bench,
    Doctor,
    Search,
}

impl InspectorTab {
    pub const PRIMARY: [Self; 4] = [Self::Overview, Self::Jobs, Self::Budget, Self::Gates];

    pub const ALL: [Self; 10] = [
        Self::Help,
        Self::Overview,
        Self::Jobs,
        Self::History,
        Self::Preview,
        Self::Budget,
        Self::Gates,
        Self::Bench,
        Self::Doctor,
        Self::Search,
    ];

    pub const fn number(self) -> u8 {
        match self {
            Self::Overview => 0,
            Self::Jobs => 8,
            Self::Help => 9,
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
            Self::Overview => "Home",
            Self::Jobs => "Jobs",
            Self::Help => "Help",
            Self::Preview => "GPU preview",
            Self::History => "History",
            Self::Budget => "Usage",
            Self::Gates => "System",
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
    pub demo_scene: Option<usize>,
    pub disconnected: bool,
    /// The operator explicitly selected the local ledger with --offline-ro.
    pub offline_ro: bool,
    pub active_tab: InspectorTab,
    // Keep the destination, not its position. A refresh can replace Mac checks with history.
    home_focus: Option<InspectorTab>,
    /// Stable identifier of the selected row in the active inspector tab.
    pub selected_id: Option<String>,
    pub search_input_active: bool,
    pub search_buffer: String,
    pub query: String,
    prior: Option<(InspectorTab, Option<String>, bool, bool)>,
    pub show_all_checks: bool,
    pub wake: Option<WakeReport>,
    pub kill_flow: KillFlowState,
    pub show_diagnostics: bool,
    pub status_notice: Option<String>,
    /// Palette chosen at runtime with `T`. `None` keeps the launch theme.
    pub theme_override: Option<ThemeName>,
    /// Meter and graph look chosen with `g`.
    pub viz_style: VizStyle,
    /// Home panel shown full screen with `z`. Read it through `zoomed()`.
    pub zoomed_panel: Option<InspectorTab>,
}

impl AppState {
    pub fn new(snapshot: CockpitSnapshot) -> Self {
        let mut s = Self {
            wake: WakeReport::from_snapshot(&snapshot),
            snapshot,
            demo: false,
            demo_scene: None,
            disconnected: false,
            offline_ro: false,
            active_tab: InspectorTab::Overview,
            home_focus: None,
            selected_id: None,
            search_input_active: false,
            search_buffer: String::new(),
            query: String::new(),
            prior: None,
            show_all_checks: false,
            kill_flow: KillFlowState::Normal,
            show_diagnostics: false,
            status_notice: None,
            theme_override: None,
            viz_style: VizStyle::default(),
            zoomed_panel: None,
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
            if !s.allowances.colab_balance_recorded {
                return (AdmissionBannerState::Hold, "No balance on record.");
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
                || !self.complete_checks()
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
    pub fn apply_snapshot(&mut self, mut next: CockpitSnapshot) {
        // A manual Mac check can be newer than the daemon's cached report.
        if self.snapshot.doctor.checked_wall_s > next.doctor.checked_wall_s {
            next.doctor = self.snapshot.doctor.clone();
        }
        if let KillFlowState::ConfirmTarget(ref frozen) = self.kill_flow
            && frozen.target_fingerprint != Self::compute_target_fingerprint(&next)
        {
            self.kill_flow = KillFlowState::Invalidated {
                reason: "Jobs changed. Press K to review them again.".to_string(),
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
        if self.offline()
            || self
                .home_focus
                .is_some_and(|tab| !self.home_panels().contains(&tab))
        {
            self.home_focus = None;
        }
        if self.offline()
            || self
                .zoomed_panel
                .is_some_and(|tab| !self.home_panels().contains(&tab))
        {
            self.zoomed_panel = None;
        }
        self.ensure_valid_selection();
    }

    pub fn compute_target_fingerprint(snap: &CockpitSnapshot) -> String {
        let mut parts: Vec<String> = snap
            .active_leases
            .iter()
            .filter(|l| l.state.potentially_burning())
            .map(|l| {
                format!(
                    "{:?}:{:?}:{:?}:{:?}:{:?}:{}:{}",
                    l.lease_id,
                    l.owner_id,
                    l.job_label,
                    l.accelerator,
                    l.lane,
                    l.state.as_str(),
                    l.rate_max_mcu_h.0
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
                summary_lines.push(format!("{}  /  {}", l.owner_id, l.job_label));
            }
        }
        FrozenKillTarget {
            lease_ids,
            summary_lines,
            target_fingerprint: Self::compute_target_fingerprint(&self.snapshot),
        }
    }

    pub fn complete_checks(&self) -> bool {
        const REQUIRED: [&str; 12] = [
            "G1", "G2", "G3", "G4", "G5", "G6", "G7", "G8", "G9", "G10", "G11", "G12",
        ];
        let gates = &self.snapshot.gates;
        gates.len() == REQUIRED.len()
            && REQUIRED
                .iter()
                .all(|id| gates.iter().any(|g| g.gate_id == *id))
    }

    pub fn visible_checks(&self) -> impl Iterator<Item = &ultra_contract::GateRecordView> {
        self.snapshot
            .gates
            .iter()
            .filter(|g| self.show_all_checks || g.status != ultra_contract::GateStatus::Pass)
    }

    pub(crate) fn home_panels(&self) -> [InspectorTab; 4] {
        use InspectorTab::{Budget, Doctor, Gates, History, Jobs};
        let s = &self.snapshot;
        // A new ledger already has a setup event, even before the first job.
        let setup = !s.doctor.checks.is_empty()
            && (s.recent_events.is_empty()
                || (!s.allowances.colab_balance_recorded
                    && s.active_leases.is_empty()
                    && s.gates
                        .iter()
                        .all(|g| g.status == ultra_contract::GateStatus::Pending)));
        [Jobs, Budget, Gates, if setup { Doctor } else { History }]
    }

    pub(crate) fn on_dashboard(&self) -> bool {
        self.active_tab == InspectorTab::Overview && !self.show_diagnostics && !self.offline()
    }

    pub(crate) fn focused_panel(&self) -> Option<InspectorTab> {
        self.home_focus
            .filter(|tab| self.on_dashboard() && self.home_panels().contains(tab))
    }

    pub(crate) fn cycle_panel(&mut self, forward: bool) {
        let panels = self.home_panels();
        let n = panels.len();
        let index = panels.iter().position(|tab| Some(*tab) == self.home_focus);
        let next = if forward {
            index.map_or(0, |i| (i + 1) % n)
        } else {
            (index.unwrap_or(0) + n - 1) % n
        };
        self.home_focus = Some(panels[next]);
        // A zoomed view follows the focus, so Enter opens the panel on screen.
        if self.zoomed_panel.is_some() {
            self.zoomed_panel = self.home_focus;
        }
    }

    pub(crate) fn clear_panel(&mut self) {
        self.home_focus = None;
        self.zoomed_panel = None;
    }

    /// The Home panel shown full screen, only while Home is visible and lists it.
    pub fn zoomed(&self) -> Option<InspectorTab> {
        self.zoomed_panel
            .filter(|tab| self.on_dashboard() && self.home_panels().contains(tab))
    }

    /// `z` on Home: zoom the focused panel, or restore the grid when zoomed.
    pub(crate) fn toggle_zoom(&mut self) {
        self.zoomed_panel = if self.zoomed().is_some() {
            None
        } else {
            self.focused_panel()
        };
    }

    pub(crate) fn toggle_details(&mut self) {
        if self.active_tab != InspectorTab::Jobs
            || (!self.offline() && !self.snapshot.active_leases.is_empty())
        {
            self.show_diagnostics = !self.show_diagnostics;
        }
    }

    pub fn cycle_page(&mut self, forward: bool) {
        let pages = InspectorTab::PRIMARY;
        let index = pages.iter().position(|page| *page == self.active_tab);
        let offset = if forward { 1 } else { pages.len() - 1 };
        self.select_tab(pages[index.map_or(0, |n| (n + offset) % pages.len())]);
    }

    pub fn current_tab_ids(&self) -> Vec<String> {
        match self.active_tab {
            InspectorTab::Overview | InspectorTab::Preview | InspectorTab::Help => vec![],
            InspectorTab::Jobs if self.offline() => vec![],
            InspectorTab::Jobs => self
                .snapshot
                .active_leases
                .iter()
                .map(|job| job.lease_id.clone())
                .collect(),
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
            InspectorTab::Gates => self.visible_checks().map(|g| g.gate_id.clone()).collect(),
            InspectorTab::Bench => self
                .snapshot
                .bench_receipts
                .iter()
                .map(|b| b.receipt_id.clone())
                .collect(),
            InspectorTab::Doctor => {
                let mut ids: Vec<String> = self
                    .snapshot
                    .doctor
                    .checks
                    .iter()
                    .map(|c| c.check_id.clone())
                    .collect();
                for svc in &self.snapshot.local_services {
                    ids.push(format!("svc:{}", svc.service_id));
                }
                if self.snapshot.colab_api.is_some() {
                    ids.push("colab:api".to_string());
                }
                ids
            }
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
        let (tab, id, all, info) =
            self.prior
                .take()
                .unwrap_or((InspectorTab::Overview, None, false, false));
        self.show_all_checks = all;
        self.show_diagnostics = info;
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
        for svc in &s.local_services {
            add(
                format!("svc:{}", svc.service_id),
                &format!("{}  {}", svc.label, svc.status_text),
                if svc.ok { "UP" } else { "DOWN" },
                &format!("{}   {}", svc.endpoint, svc.detail),
            );
        }
        if let Some(c) = &s.colab_api {
            add(
                "colab:api".to_string(),
                &format!("GCP Colab APIs · {}", c.summary),
                &c.project_id,
                &format!(
                    "colaboratory={} notebook={} budgets={} cli={}",
                    c.colaboratory_enabled,
                    c.notebook_enabled,
                    c.billing_budgets_enabled,
                    c.colab_cli_installed
                ),
            );
        }
        rows
    }

    pub fn select_tab(&mut self, tab: InspectorTab) {
        self.zoomed_panel = None;
        if tab == InspectorTab::Overview {
            self.clear_panel();
        }
        if self.active_tab != tab {
            self.prior = Some((
                self.active_tab,
                self.selected_id.take(),
                self.show_all_checks,
                self.show_diagnostics,
            ));
        }
        self.show_diagnostics = false;
        self.show_all_checks = false;
        self.active_tab = tab;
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
