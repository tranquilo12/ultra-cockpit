use super::{Panel, PanelSpec, clock, cu};
use crate::{AppState, InspectorTab};
use ratatui::layout::Rect;
use ultra_domain::{Accelerator, LaneKind, MilliCu};

fn preview_body(p: &mut Panel<'_>, state: &AppState, framed: bool) {
    let s = &state.snapshot;
    let t = p.theme;
    let w = p.w();
    if state.offline() || state.missing_release() || s.reconciliation_pending {
        if !framed {
            p.line(0, "GPU rate preview", t.heading());
        }
        p.line(
            if framed { 0 } else { 2 },
            "Check the current jobs before a comparison.",
            p.focus,
        );
        return;
    }
    let tpu = s
        .active_leases
        .iter()
        .find(|l| l.lane == LaneKind::Tpu && l.state.potentially_burning());
    let base = tpu.map_or(0, |l| l.rate_max_mcu_h.0);
    let limit = s.max_combined_rate_mcu_h.0;

    let mut y = 0u16;
    if !framed {
        p.text(0, 0, 21, "GPU rate preview", t.heading());
        p.right(
            0,
            w,
            w.saturating_sub(22),
            format!(
                "{}   /   CU/h",
                tpu.map_or("No active TPU", |l| l.accelerator.short_name())
            ),
            t.secondary(),
        );
        y = if p.h() >= 9 { 2 } else { 1 };
    }

    let show_headers = p.h() >= y + 6;
    if show_headers {
        for (x, width, name) in [
            (0, 10, "GPU"),
            (10, 10, "Total"),
            (22, 13, "Margin"),
            (37, 13, "Rate test"),
        ] {
            if x == 10 || x == 22 {
                p.right(y, x + width, width, name, t.secondary());
            } else {
                p.text(y, x, width, name, t.secondary());
            }
        }
        y += 1;
    }

    let first = y;
    for (i, gpu) in [
        Accelerator::G4Blackwell,
        Accelerator::A100_80G,
        Accelerator::L4Ada,
    ]
    .into_iter()
    .enumerate()
    {
        let row = first + i as u16;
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
            row,
            0,
            10,
            gpu.short_name(),
            if active { t.heading() } else { t.body() },
        );
        p.right(row, 20, 10, cu(MilliCu(total)), t.body());
        p.right(
            row,
            35,
            13,
            format!(
                "{} {}",
                cu(MilliCu(margin.saturating_abs())),
                if margin < 0 { "over" } else { "free" }
            ),
            t.body(),
        );
        let verdict_style = if margin < 0 {
            t.danger()
        } else if !t.is_mono() {
            t.good()
        } else {
            t.body()
        };
        p.text(row, 37, 11, verdict, verdict_style);
        if active {
            p.right(row, w, 7, "Current", t.secondary());
        }
    }
    p.line(
        first + 3,
        "CU means compute units. All other job checks apply.",
        t.secondary(),
    );
    if first + 5 < p.h() {
        p.line(
            first + 5,
            format!("Limit {} CU/h. No job changes.", cu(MilliCu(limit))),
            t.body(),
        );
        if first + 10 < p.h() {
            let start = first + 7;
            let max = Accelerator::A100_80G
                .surged_rate_mcu_h()
                .0
                .saturating_add(base)
                .max(limit)
                .max(1);
            let chart = w.saturating_sub(14);
            let limit_ratio = (limit.max(0) as f64 / max as f64).clamp(0.0, 1.0);
            for (i, gpu) in [
                Accelerator::G4Blackwell,
                Accelerator::A100_80G,
                Accelerator::L4Ada,
            ]
            .into_iter()
            .enumerate()
            {
                let row = start + i as u16;
                let total = base.saturating_add(gpu.surged_rate_mcu_h().0);
                let ratio = super::raw_ratio(total, limit).unwrap_or(0.0);
                let bar_style = p.usage_style(ratio);
                p.text(row, 0, 10, gpu.short_name(), t.secondary());
                p.track_meter(
                    row,
                    11,
                    chart,
                    total,
                    max,
                    Some(limit_ratio),
                    bar_style,
                    state.viz_style,
                );
            }
            p.right(start + 3, w, 26, "Rate limit", t.secondary());
        }
    }
}

fn preview(p: &mut Panel<'_>, state: &AppState) {
    if p.h() < 10 {
        preview_body(p, state, false);
        return;
    }
    let s = &state.snapshot;
    let tpu = s
        .active_leases
        .iter()
        .find(|l| l.lane == LaneKind::Tpu && l.state.potentially_burning());
    let right = if state.offline() || state.missing_release() || s.reconciliation_pending {
        "Read only".to_owned()
    } else {
        format!(
            "{}  /  CU/h",
            tpu.map_or("No active TPU", |l| l.accelerator.short_name())
        )
    };
    let box_h = p.h().saturating_sub(u16::from(p.h() >= 24));
    let rect = Rect::new(p.area.x, p.area.y, p.w(), box_h);
    let inner = p.panel_box(
        rect,
        &PanelSpec {
            title: "GPU rate preview",
            right_title: Some(&right),
            badge_left: Some("Preview only — cannot start or modify jobs"),
            focused: true,
            emergency: state.is_emergency_active(),
            ..PanelSpec::default()
        },
    );
    p.with_area(inner, |p| preview_body(p, state, true));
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
        InspectorTab::Doctor => {
            let mut list: Vec<Row> = s
                .doctor
                .checks
                .iter()
                .map(|c| Row {
                    label: c.summary.clone(),
                    value: if c.ok { "OK" } else { "Check" }.into(),
                    notes: vec![c.detail.clone(), c.category.clone()],
                })
                .collect();
            for svc in &s.local_services {
                let lat = svc
                    .latency_ms
                    .map(|m| format!("{m}ms"))
                    .unwrap_or_else(|| "timeout".into());
                list.push(Row {
                    label: format!("{} · {}", svc.label, svc.status_text),
                    value: if svc.ok { "OK" } else { "Check" }.into(),
                    notes: vec![format!("{}   ({lat})", svc.endpoint), svc.detail.clone()],
                });
            }
            if let Some(c) = &s.colab_api {
                list.push(Row {
                    label: format!("GCP Colab APIs · {}", c.summary),
                    value: if c.colaboratory_enabled { "OK" } else { "Off" }.into(),
                    notes: vec![
                        format!(
                            "project={}  colaboratory={}  notebook={}  budgets={}",
                            c.project_id,
                            c.colaboratory_enabled,
                            c.notebook_enabled,
                            c.billing_budgets_enabled
                        ),
                        format!("colab CLI installed: {}", c.colab_cli_installed),
                    ],
                });
            }
            list
        }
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

fn render_list_body(
    p: &mut Panel<'_>,
    state: &AppState,
    data: &[Row],
    selected: usize,
    framed: bool,
) {
    let t = p.theme;
    let w = p.w();
    let mut y = 0u16;
    if !framed {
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
        y = if p.h() < 9 { 1 } else { 2 };
    } else if state.active_tab == InspectorTab::Search && p.h() >= 5 {
        let label = if state.query.is_empty() {
            "Matching records".to_owned()
        } else {
            format!("Query   {}", state.query)
        };
        p.line(0, label, t.secondary());
        y = 1;
    }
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
        if y >= p.h() {
            break;
        }
        let current = i == selected;
        let right = if row.value.is_empty() { 0 } else { 15 };
        let style = if current { t.heading() } else { t.body() };
        if current {
            p.text(y, 0, 2, t.glyphs.sel_mark, p.focus);
        }
        p.text(y, 2, w.saturating_sub(2 + right), &row.label, style);
        let val_style = if !t.is_mono() && row.value == "OK" {
            t.good()
        } else if !t.is_mono() && matches!(row.value.as_str(), "Check" | "Fail") {
            t.danger()
        } else {
            style
        };
        p.right(y, w, right, &row.value, val_style);
        if current {
            p.highlight(y, 1);
        }
        y += 1;
        if current {
            for note in &row.notes {
                if y >= p.h() {
                    break;
                }
                p.text(y, 2, w.saturating_sub(2), note, t.secondary());
                y += 1;
            }
        }
    }
}

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    if state.active_tab == InspectorTab::Preview {
        return preview(p, state);
    }
    let data = rows(state);
    let selected = state.selected_index().unwrap_or(0);
    if p.h() < 8 {
        render_list_body(p, state, &data, selected, false);
        return;
    }
    let right = if data.is_empty() {
        None
    } else {
        Some(format!("{} / {}", selected + 1, data.len()))
    };
    let sep = p.theme.glyphs.sep_dot;
    let badge = if state.active_tab == InspectorTab::Search && !state.query.is_empty() {
        format!("Filter: {} {sep} [Esc] Back", state.query)
    } else {
        format!("[j/k] Select {sep} [Esc] Back")
    };
    let box_h = p.h().saturating_sub(u16::from(p.h() >= 24));
    let rect = Rect::new(p.area.x, p.area.y, p.w(), box_h);
    let inner = p.panel_box(
        rect,
        &PanelSpec {
            title: state.active_tab.label(),
            right_title: right.as_deref(),
            badge_left: Some(&badge),
            focused: true,
            emergency: state.is_emergency_active(),
            ..PanelSpec::default()
        },
    );
    p.with_area(inner, |p| render_list_body(p, state, &data, selected, true));
}
