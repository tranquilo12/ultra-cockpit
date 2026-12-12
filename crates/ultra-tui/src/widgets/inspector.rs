use super::{Panel, clock, leases::format_int};
use crate::{AppState, InspectorTab};
use ultra_contract::{GateStatus, SocketEvidenceState};
use ultra_domain::{Accelerator, LaneKind};

pub fn overview(p: &mut Panel<'_>, state: &AppState, dual: bool) {
    let t = p.theme;
    let s = &state.snapshot;
    let w = p.w();
    let passed = s
        .gates
        .iter()
        .filter(|g| g.status == GateStatus::Pass)
        .count();
    let socket = match s.colab_socket_evidence {
        SocketEvidenceState::Pass => "Clear",
        SocketEvidenceState::Stale => "Stale",
        SocketEvidenceState::Violation => "Violation",
        SocketEvidenceState::Unknown => "Unknown",
    };
    let compact = p.h() < 10;
    let mut y = if dual || compact { 0 } else { 1 };
    if !dual {
        let a = &s.allowances;
        p.line(
            y,
            format!(
                "{} CU left    Floor {} CU    GCP {} / {}",
                a.colab_available_mcu.format_cu_short(),
                a.colab_floor_mcu.format_cu_short(),
                a.gcp_spent_uusd.format_usd(),
                a.gcp_active_cap_uusd.format_usd()
            ),
            t.body(),
        );
        y += if compact { 1 } else { 2 };
    }
    p.text(y, 0, 16, "System checks", t.heading());
    p.right(
        y,
        w,
        w - 18,
        format!(
            "{} of {} gates {}",
            passed,
            s.gates.len(),
            if s.daemon_connected && !state.disconnected {
                "current"
            } else {
                "at last check"
            }
        ),
        t.body(),
    );
    y += if compact { 1 } else { 2 };
    if compact {
        p.line(
            y,
            format!(
                "Mac {}   /   Socket {socket}   /   Queue {}",
                s.mac_binding_status,
                s.outbox_pending.len()
            ),
            t.secondary(),
        );
        y += 1;
    } else {
        for (label, value) in [("Mac", &*s.mac_binding_status), ("Colab socket", socket)] {
            p.text(y, 0, 14, label, t.secondary());
            p.right(y, w, w - 16, value, t.body());
            y += 1;
        }
    }
    if let Some(g) = s.gates.iter().find(|g| g.status != GateStatus::Pass)
        && !s.admission_reason.contains(&g.gate_id)
    {
        p.text(
            y,
            0,
            w - 15,
            format!("{}   {}", g.gate_id, g.evidence_summary),
            t.body(),
        );
        p.right(y, w, 14, g.status.as_str(), t.heading());
        y += 1;
    }
    if s.reconciliation_pending
        && let Some(wake) = &state.wake
    {
        p.line(y, format!("Before   {}", wake.previous), t.body());
        p.line(
            y + 1,
            format!("{} UTC   Up to {}", clock(wake.time), wake.rate),
            t.body(),
        );
        y += 2;
    }
    if compact {
        p.line(
            y,
            format!(
                "Video {} / {}   Music {} / {}",
                format_int(s.allowances.flow_video_used.0),
                format_int(s.allowances.flow_video_cap.0),
                format_int(s.allowances.flow_music_used.0),
                format_int(s.allowances.flow_music_cap.0)
            ),
            t.secondary(),
        );
        return;
    }
    y += if p.h() >= 19 { 3 } else { 1 };
    p.text(y, 0, 15, "Recent events", t.heading());
    p.right(y, w, 14, "UTC", t.secondary());
    y += if dual { 2 } else { 1 };
    if s.recent_events.is_empty() {
        p.line(y, "No events yet", t.secondary())
    }
    for e in s.recent_events.iter().take(5) {
        p.text(y, 0, w - 11, &e.summary, t.body());
        p.right(y, w, 8, clock(e.wall_s), t.secondary());
        y += 1;
    }
}

fn preview(p: &mut Panel<'_>, state: &AppState) {
    let s = &state.snapshot;
    let t = p.theme;
    let w = p.w();
    if state.disconnected
        || !s.daemon_connected
        || state.missing_release()
        || s.reconciliation_pending
    {
        p.line(0, "GPU rate preview", t.heading());
        p.line(2, "Check the current leases before a comparison.", p.focus);
        return;
    }
    let tpu = s
        .active_leases
        .iter()
        .find(|l| l.lane == LaneKind::Tpu && l.state.potentially_burning());
    let base = tpu.map_or(0, |l| l.rate_max_mcu_h.0);
    let limit = s.max_combined_rate_mcu_h.0;
    p.text(0, 0, 21, "GPU rate preview", t.heading());
    p.right(
        0,
        w,
        w - 22,
        format!(
            "{}   /   mCU/h",
            tpu.map_or("No active TPU", |l| l.accelerator.short_name())
        ),
        t.secondary(),
    );
    let first = if p.h() >= 9 { 3 } else { 1 };
    if first == 3 {
        for (x, width, name) in [
            (0, 10, "GPU"),
            (10, 10, "Total"),
            (22, 13, "Margin"),
            (37, 13, "Rate test"),
        ] {
            if x == 10 || x == 22 {
                p.right(2, x + width, width, name, t.secondary())
            } else {
                p.text(2, x, width, name, t.secondary())
            }
        }
    }
    for (i, gpu) in [
        Accelerator::G4Blackwell,
        Accelerator::A100_80G,
        Accelerator::L4Ada,
    ]
    .into_iter()
    .enumerate()
    {
        let y = first + i as u16;
        let total = base.saturating_add(gpu.surged_rate_mcu_h().0);
        let margin = limit.saturating_sub(total);
        let verdict = if margin < 0 {
            "Over limit"
        } else {
            "Fits rate"
        };
        let active = s
            .active_leases
            .iter()
            .any(|l| l.accelerator == gpu && l.state.potentially_burning());
        p.text(
            y,
            0,
            10,
            gpu.short_name(),
            if active { t.heading() } else { t.body() },
        );
        p.right(y, 20, 10, format_int(total), t.body());
        p.right(
            y,
            35,
            13,
            format!(
                "{} {}",
                format_int(margin.saturating_abs()),
                if margin < 0 { "over" } else { "free" }
            ),
            t.body(),
        );
        p.text(
            y,
            37,
            11,
            verdict,
            if margin < 0 { p.focus } else { t.body() },
        );
        if active {
            p.right(y, w, 7, "Current", t.secondary())
        }
    }
    p.line(
        first + 3,
        "Rate only. All other admission checks apply.",
        t.secondary(),
    );
    if p.h() > 8 {
        p.line(
            first + 5,
            format!("Limit {} mCU/h. No lease changes.", format_int(limit)),
            t.body(),
        );
        if p.h() >= 15 {
            let start = first + 7;
            let max = Accelerator::A100_80G
                .surged_rate_mcu_h()
                .0
                .saturating_add(base)
                .max(limit);
            let chart = w - 14;
            let tick = (i128::from(limit) * i128::from(chart) / i128::from(max.max(1))) as u16;
            for (i, gpu) in [
                Accelerator::G4Blackwell,
                Accelerator::A100_80G,
                Accelerator::L4Ada,
            ]
            .into_iter()
            .enumerate()
            {
                let y = start + i as u16;
                let total = base.saturating_add(gpu.surged_rate_mcu_h().0);
                p.text(y, 0, 10, gpu.short_name(), t.secondary());
                p.meter(
                    y,
                    11,
                    chart,
                    total,
                    max,
                    if total > limit { p.focus } else { t.body() },
                );
                p.text(y, 11 + tick, 1, t.glyphs.v_rule, t.heading());
            }
            p.right(start + 3, w, 26, "Rate limit", t.secondary());
        }
    }
}

struct Row {
    label: String,
    value: String,
    notes: Vec<String>,
}

fn rows(state: &AppState) -> Vec<Row> {
    let s = &state.snapshot;
    match state.active_tab {
        InspectorTab::Budget => s
            .owners
            .iter()
            .map(|o| Row {
                label: o.owner_id.clone(),
                value: format!("{} CU", o.colab_limit_mcu.format_cu_short()),
                notes: vec![
                    format!(
                        "{} / {} CU   GCP {} / {}",
                        o.colab_used_mcu.format_cu(),
                        o.colab_limit_mcu.format_cu_short(),
                        o.gcp_used_uusd.format_usd(),
                        o.gcp_limit_uusd.format_usd()
                    ),
                    format!(
                        "Video {} / {}   Music {} / {}",
                        o.flow_video_used.0,
                        o.flow_video_limit.0,
                        o.flow_music_used.0,
                        o.flow_music_limit.0
                    ),
                ],
            })
            .collect(),
        InspectorTab::Gates => s
            .gates
            .iter()
            .map(|g| Row {
                label: format!("{:<4} {}", g.gate_id, g.evidence_summary),
                value: format!("{}  {:>4}", g.status.as_str(), g.age_label),
                notes: vec![g.detail.clone(), format!("Audit #{}", g.gate_seq)],
            })
            .collect(),
        InspectorTab::Bench => s
            .bench_receipts
            .iter()
            .map(|b| Row {
                label: b.experiment.clone(),
                value: format!("{:?}", b.verdict),
                notes: vec![
                    format!(
                        "KL {:.4}   PPL {:+.3}%   T4 {}/{}",
                        b.kl_divergence, b.ppl_delta_pct, b.tier4_passed, b.tier4_total
                    ),
                    format!("NLL {:+.3}   Revision {}", b.delta_nll, b.model_rev),
                ],
            })
            .collect(),
        InspectorTab::Doctor => s
            .doctor
            .checks
            .iter()
            .map(|c| Row {
                label: c.summary.clone(),
                value: if c.ok { "OK" } else { "Check" }.into(),
                notes: vec![c.detail.clone(), c.category.clone()],
            })
            .collect(),
        InspectorTab::Search => state
            .results()
            .into_iter()
            .map(|r| Row {
                label: r.title,
                value: String::new(),
                notes: vec![r.detail, r.source],
            })
            .collect(),
        InspectorTab::History => s
            .recent_events
            .iter()
            .map(|e| Row {
                label: format!("#{}  {}", e.event_id, e.summary),
                value: clock(e.wall_s),
                notes: vec![e.summary.clone(), format!("{}   UTC", e.severity)],
            })
            .collect(),
        _ => vec![],
    }
}

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    if state.active_tab == InspectorTab::Preview {
        return preview(p, state);
    }
    let t = p.theme;
    let w = p.w();
    let data = rows(state);
    let selected = state.selected_index().unwrap_or(0);
    p.text(0, 0, 16, state.active_tab.label(), t.heading());
    if !data.is_empty() {
        p.right(
            0,
            w,
            16,
            format!("{} / {}", selected + 1, data.len()),
            t.secondary(),
        );
    }
    let mut y = if p.h() < 9 { 1 } else { 2 };
    if state.active_tab == InspectorTab::History
        && let Some(wake) = &state.wake
    {
        p.line(y, format!("Before   {}", wake.previous), t.body());
        p.line(
            y + 1,
            format!(
                "{} UTC   Interruption   Up to {}",
                clock(wake.time),
                wake.rate
            ),
            t.body(),
        );
        y += 2;
    }
    if data.is_empty() {
        p.line(
            y,
            if state.active_tab == InspectorTab::Search {
                "No matching titles in this snapshot."
            } else {
                "No records yet."
            },
            t.secondary(),
        );
        return;
    }
    let room = p.h().saturating_sub(y + 2).max(1) as usize;
    let first = (selected + 1).saturating_sub(room);
    for (i, row) in data.iter().enumerate().skip(first).take(room) {
        let current = i == selected;
        let right = if row.value.is_empty() { 0 } else { 15 };
        let style = if current { t.heading() } else { t.body() };
        if current {
            p.text(y, 0, 2, t.glyphs.sel_mark, p.focus)
        }
        p.text(y, 2, w - 2 - right, &row.label, style);
        p.right(y, w, right, &row.value, style);
        y += 1;
        if current {
            for note in &row.notes {
                p.text(y, 2, w - 2, note, t.secondary());
                y += 1;
            }
        }
    }
}
