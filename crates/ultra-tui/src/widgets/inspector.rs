use super::{Panel, clock, cu};
use crate::{AppState, InspectorTab};

use ultra_domain::{Accelerator, LaneKind, MilliCu};

fn preview(p: &mut Panel<'_>, state: &AppState) {
    let s = &state.snapshot;
    let t = p.theme;
    let w = p.w();
    if state.offline() || state.missing_release() || s.reconciliation_pending {
        p.line(0, "GPU rate preview", t.heading());
        p.line(2, "Check the current jobs before a comparison.", p.focus);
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
            "{}   /   CU/h",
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
        p.right(y, 20, 10, cu(MilliCu(total)), t.body());
        p.right(
            y,
            35,
            13,
            format!(
                "{} {}",
                cu(MilliCu(margin.saturating_abs())),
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
        "CU means compute units. All other job checks apply.",
        t.secondary(),
    );
    if p.h() > 8 {
        p.line(
            first + 5,
            format!("Limit {} CU/h. No job changes.", cu(MilliCu(limit))),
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
        if current {
            p.highlight(y, 1);
        }
        y += 1;
        if current {
            for note in &row.notes {
                p.text(y, 2, w - 2, note, t.secondary());
                y += 1;
            }
        }
    }
}
