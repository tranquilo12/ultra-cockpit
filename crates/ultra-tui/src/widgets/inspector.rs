use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ultra_contract::GateStatus;
use ultra_domain::BenchVerdict;

use crate::layout::LayoutMode;
use crate::sanitize::{pad_left_cells, pad_right_cells, truncate_cells};
use crate::state::{AppState, InspectorTab};
use crate::theme::Theme;
use crate::widgets::leases::format_int;

pub fn render_inspector(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    theme: &Theme,
    mode: LayoutMode,
) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2), // Tab bar + blank separator row
            Constraint::Min(6),    // Active tab table
            Constraint::Length(if mode == LayoutMode::Wide { 9 } else { 6 }), // Selected evidence detail
        ])
        .split(area);

    render_tab_bar(frame, chunks[0], state, theme);
    render_tab_table(frame, chunks[1], state, theme);
    render_selected_detail(frame, chunks[2], state, theme);
}

pub fn render_inspector_compact(frame: &mut Frame<'_>, area: Rect, state: &AppState, theme: &Theme) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(2)])
        .split(area);
    render_tab_bar(frame, chunks[0], state, theme);
    render_tab_table(frame, chunks[1], state, theme);
}

fn render_tab_bar(frame: &mut Frame<'_>, area: Rect, state: &AppState, theme: &Theme) {
    let emergency = state.is_emergency_active();
    let mut spans = Vec::new();
    for (idx, tab) in InspectorTab::ALL.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled("  ", theme.body()));
        }
        if *tab == state.active_tab {
            spans.push(Span::styled(
                format!("[{} {}]", tab.number(), tab.label()),
                theme.active_tab(emergency),
            ));
        } else {
            spans.push(Span::styled(
                format!("{} {}", tab.number(), tab.label()),
                theme.secondary(),
            ));
        }
    }
    frame.render_widget(Paragraph::new(vec![Line::from(spans)]), area);
}

fn render_tab_table(frame: &mut Frame<'_>, area: Rect, state: &AppState, theme: &Theme) {
    if area.height == 0 {
        return;
    }
    let ascii = theme.glyphs.ascii_only;
    let emergency = state.is_emergency_active();
    let w = area.width as usize;
    let max_data_rows = (area.height as usize).saturating_sub(1);
    let selected_idx = state.selected_index().unwrap_or(0);

    let mut lines: Vec<Line<'_>> = Vec::new();

    match state.active_tab {
        InspectorTab::Budget => {
            let name_w = w.saturating_sub(36).max(14);
            lines.push(Line::from(Span::styled(
                format!(
                    "{} {} {} {} {}",
                    pad_left_cells("Owner", name_w, ascii),
                    pad_right_cells("CU", 8, ascii),
                    pad_right_cells("GCP$", 9, ascii),
                    pad_right_cells("Vid", 7, ascii),
                    pad_right_cells("Mus", 7, ascii),
                ),
                theme.secondary(),
            )));
            let offset = scroll_offset(selected_idx, max_data_rows, state.snapshot.owners.len());
            for (i, o) in state
                .snapshot
                .owners
                .iter()
                .enumerate()
                .skip(offset)
                .take(max_data_rows)
            {
                let is_sel = state.selected_id.as_deref() == Some(o.owner_id.as_str());
                let row_txt = format!(
                    "{} {} {} {} {}",
                    pad_left_cells(&o.owner_id, name_w, ascii),
                    pad_right_cells(
                        &format!(
                            "{}/{}",
                            o.colab_used_mcu.0 / 1_000,
                            o.colab_limit_mcu.0 / 1_000
                        ),
                        8,
                        ascii
                    ),
                    pad_right_cells(&o.gcp_limit_uusd.format_usd(), 9, ascii),
                    pad_right_cells(&format_int(o.flow_video_limit.0), 7, ascii),
                    pad_right_cells(&format_int(o.flow_music_limit.0), 7, ascii),
                );
                let style = if is_sel {
                    theme.selected_row()
                } else {
                    theme.body()
                };
                let _ = i;
                lines.push(Line::from(Span::styled(
                    truncate_cells(&row_txt, w, ascii),
                    style,
                )));
            }
        }
        InspectorTab::Gates => {
            let ev_w = w.saturating_sub(24).max(12);
            lines.push(Line::from(Span::styled(
                format!(
                    "{} {} {} {}",
                    pad_left_cells("Gate", 6, ascii),
                    pad_left_cells("Result", 9, ascii),
                    pad_left_cells("Evidence", ev_w, ascii),
                    pad_right_cells("Age", 6, ascii),
                ),
                theme.secondary(),
            )));
            let offset = scroll_offset(selected_idx, max_data_rows, state.snapshot.gates.len());
            for g in state
                .snapshot
                .gates
                .iter()
                .skip(offset)
                .take(max_data_rows)
            {
                let is_sel = state.selected_id.as_deref() == Some(g.gate_id.as_str());
                if is_sel {
                    let row = format!(
                        "{} {} {} {}",
                        pad_left_cells(&g.gate_id, 6, ascii),
                        pad_left_cells(g.status.as_str(), 9, ascii),
                        pad_left_cells(&g.evidence_summary, ev_w, ascii),
                        pad_right_cells(&g.age_label, 6, ascii),
                    );
                    lines.push(Line::from(Span::styled(
                        truncate_cells(&row, w, ascii),
                        theme.selected_row(),
                    )));
                } else {
                    let st_style = match g.status {
                        GateStatus::Pass => theme.accent(emergency),
                        GateStatus::Fail => theme.danger(),
                        GateStatus::Stale | GateStatus::Pending => theme.hold(),
                    };
                    lines.push(Line::from(vec![
                        Span::styled(pad_left_cells(&g.gate_id, 7, ascii), theme.heading()),
                        Span::styled(pad_left_cells(g.status.as_str(), 10, ascii), st_style),
                        Span::styled(
                            pad_left_cells(&g.evidence_summary, ev_w + 1, ascii),
                            theme.body(),
                        ),
                        Span::styled(pad_right_cells(&g.age_label, 6, ascii), theme.secondary()),
                    ]));
                }
            }
        }
        InspectorTab::Bench => {
            let exp_w = w.saturating_sub(36).max(12);
            lines.push(Line::from(Span::styled(
                format!(
                    "{} {} {} {} {}",
                    pad_left_cells("Experiment", exp_w, ascii),
                    pad_right_cells("KL", 8, ascii),
                    pad_right_cells("PPL%", 7, ascii),
                    pad_right_cells("T4", 6, ascii),
                    pad_right_cells("Verdict", 8, ascii),
                ),
                theme.secondary(),
            )));
            if state.snapshot.bench_receipts.is_empty() {
                lines.push(Line::from(Span::styled(
                    "No bench_receipts logged yet.",
                    theme.secondary(),
                )));
            } else {
                let offset =
                    scroll_offset(selected_idx, max_data_rows, state.snapshot.bench_receipts.len());
                for b in state
                    .snapshot
                    .bench_receipts
                    .iter()
                    .skip(offset)
                    .take(max_data_rows)
                {
                    let is_sel = state.selected_id.as_deref() == Some(b.receipt_id.as_str());
                    let v_str = match b.verdict {
                        BenchVerdict::Pass => "PASS",
                        BenchVerdict::Fail => "FAIL",
                    };
                    let row = format!(
                        "{} {} {} {} {}",
                        pad_left_cells(&b.experiment, exp_w, ascii),
                        pad_right_cells(&format!("{:.4}", b.kl_divergence), 8, ascii),
                        pad_right_cells(&format!("{:+.2}", b.ppl_delta_pct), 7, ascii),
                        pad_right_cells(&format!("{}/{}", b.tier4_passed, b.tier4_total), 6, ascii),
                        pad_right_cells(v_str, 8, ascii),
                    );
                    let style = if is_sel {
                        theme.selected_row()
                    } else if b.verdict == BenchVerdict::Fail {
                        theme.danger()
                    } else {
                        theme.body()
                    };
                    lines.push(Line::from(Span::styled(
                        truncate_cells(&row, w, ascii),
                        style,
                    )));
                }
            }
        }
        InspectorTab::Doctor => {
            let sum_w = w.saturating_sub(16).max(12);
            lines.push(Line::from(Span::styled(
                format!(
                    "{} {} {}",
                    pad_left_cells("Status", 7, ascii),
                    pad_left_cells("Area", 11, ascii),
                    pad_left_cells("Check", sum_w, ascii),
                ),
                theme.secondary(),
            )));
            let offset =
                scroll_offset(selected_idx, max_data_rows, state.snapshot.doctor.checks.len());
            for c in state
                .snapshot
                .doctor
                .checks
                .iter()
                .skip(offset)
                .take(max_data_rows)
            {
                let is_sel = state.selected_id.as_deref() == Some(c.check_id.as_str());
                let st = if c.ok { "PASS" } else { "FAIL" };
                let row = format!(
                    "{} {} {}",
                    pad_left_cells(st, 7, ascii),
                    pad_left_cells(&c.category, 11, ascii),
                    pad_left_cells(&c.summary, sum_w, ascii),
                );
                let style = if is_sel {
                    theme.selected_row()
                } else if !c.ok {
                    theme.danger()
                } else {
                    theme.body()
                };
                lines.push(Line::from(Span::styled(
                    truncate_cells(&row, w, ascii),
                    style,
                )));
            }
        }
        InspectorTab::Search => {
            let prompt = if state.search_input_active {
                format!("/ {}_", state.search_buffer)
            } else if !state.search_buffer.is_empty() {
                format!("Query: {}  (press / to edit)", state.search_buffer)
            } else if !state.snapshot.search_query.is_empty() {
                format!("Query: {}", state.snapshot.search_query)
            } else {
                "Press / to search t3code-voice rag.db (mode=ro)".to_string()
            };
            lines.push(Line::from(Span::styled(
                truncate_cells(&prompt, w, ascii),
                if state.search_input_active {
                    theme.accent(emergency)
                } else {
                    theme.secondary()
                },
            )));
            if state.snapshot.search_results.is_empty() {
                lines.push(Line::from(Span::styled(
                    "No search hits returned.",
                    theme.secondary(),
                )));
            } else {
                let title_w = w.saturating_sub(26).max(10);
                let offset = scroll_offset(
                    selected_idx,
                    max_data_rows,
                    state.snapshot.search_results.len(),
                );
                for h in state
                    .snapshot
                    .search_results
                    .iter()
                    .skip(offset)
                    .take(max_data_rows)
                {
                    let is_sel = state.selected_id.as_deref() == Some(h.hit_id.as_str());
                    let row = format!(
                        "{} {} {} {}",
                        pad_left_cells(h.tier.as_str(), 12, ascii),
                        pad_left_cells(&h.source_repo, 12, ascii),
                        pad_left_cells(&h.title, title_w, ascii),
                        pad_right_cells(&format!("{:.3}", h.rrf_score), 6, ascii),
                    );
                    let style = if is_sel {
                        theme.selected_row()
                    } else {
                        theme.body()
                    };
                    lines.push(Line::from(Span::styled(
                        truncate_cells(&row, w, ascii),
                        style,
                    )));
                }
            }
        }
    }

    frame.render_widget(Paragraph::new(lines), area);
}

fn render_selected_detail(frame: &mut Frame<'_>, area: Rect, state: &AppState, theme: &Theme) {
    if area.height < 2 {
        return;
    }
    let ascii = theme.glyphs.ascii_only;
    let w = area.width as usize;
    let mut lines = Vec::new();
    lines.push(Line::from(Span::styled(
        "Selected evidence",
        theme.secondary(),
    )));

    let dot = theme.glyphs.sep_dot;
    let detail_lines: Vec<String> = match state.active_tab {
        InspectorTab::Gates => state
            .selected_id
            .as_deref()
            .and_then(|id| state.snapshot.gates.iter().find(|g| g.gate_id == id))
            .map(|g| {
                vec![
                    format!("{} [{}] {dot} seq #{} {dot} {}", g.gate_id, g.status.as_str(), g.gate_seq, g.evidence_summary),
                    g.detail.clone(),
                ]
            })
            .unwrap_or_else(|| vec!["Select a gate with j/k.".to_string()]),
        InspectorTab::Budget => state
            .selected_id
            .as_deref()
            .and_then(|id| state.snapshot.owners.iter().find(|o| o.owner_id == id))
            .map(|o| {
                vec![
                    format!(
                        "{}: Colab {}/{} CU {dot} GCP {}/{}",
                        o.owner_id,
                        o.colab_used_mcu.format_cu_short(),
                        o.colab_limit_mcu.format_cu_short(),
                        o.gcp_used_uusd.format_usd(),
                        o.gcp_limit_uusd.format_usd(),
                    ),
                    format!(
                        "Flow Video {}/{} {dot} Flow Music {}/{}",
                        format_int(o.flow_video_used.0),
                        format_int(o.flow_video_limit.0),
                        format_int(o.flow_music_used.0),
                        format_int(o.flow_music_limit.0),
                    ),
                ]
            })
            .unwrap_or_else(|| vec!["12 repository owners + ultra-cockpit shared infra.".to_string()]),
        InspectorTab::Bench => state
            .selected_id
            .as_deref()
            .and_then(|id| state.snapshot.bench_receipts.iter().find(|b| b.receipt_id == id))
            .map(|b| {
                vec![
                    format!("{} (rev {}) - {:?}", b.experiment, b.model_rev, b.verdict),
                    format!(
                        "KL {:.4} (<=0.0025) {dot} PPL {:+.3}% (<=+0.50%) {dot} dNLL {:+.3} (<=+0.05) {dot} T4 {}/{}",
                        b.kl_divergence, b.ppl_delta_pct, b.delta_nll, b.tier4_passed, b.tier4_total
                    ),
                ]
            })
            .unwrap_or_else(|| vec!["Required pass gates: KL<=0.0025, PPL<=+0.50%, dNLL<=+0.05, T4=22/22.".to_string()]),
        InspectorTab::Doctor => state
            .selected_id
            .as_deref()
            .and_then(|id| state.snapshot.doctor.checks.iter().find(|c| c.check_id == id))
            .map(|c| vec![c.summary.clone(), c.detail.clone()])
            .unwrap_or_else(|| vec!["Press d to re-run read-only host audit.".to_string()]),
        InspectorTab::Search => state
            .selected_id
            .as_deref()
            .and_then(|id| state.snapshot.search_results.iter().find(|h| h.hit_id == id))
            .map(|h| {
                vec![
                    format!("{} ({}) {dot} tier {} {dot} rrf {:.3}", h.title, h.source_repo, h.tier.as_str(), h.rrf_score),
                    h.snippet.clone(),
                ]
            })
            .unwrap_or_else(|| vec!["Revision 2.1: t3code-voice owns rag.db mode=ro search.".to_string()]),
    };

    for l in detail_lines.into_iter().take((area.height as usize).saturating_sub(1)) {
        lines.push(Line::from(Span::styled(
            truncate_cells(&l, w, ascii),
            theme.body(),
        )));
    }

    if state.show_diagnostics && lines.len() < area.height as usize {
        let diag = format!(
            "Diagnostics: seq #{} {dot} read {:.1} ms {dot} proto v{}",
            state.snapshot.snapshot_seq,
            state.snapshot.diagnostics_latency_ms_tenths as f64 / 10.0,
            state.snapshot.protocol_version
        );
        lines.push(Line::from(Span::styled(
            truncate_cells(&diag, w, ascii),
            theme.secondary(),
        )));
    }

    frame.render_widget(Paragraph::new(lines), area);
}

fn scroll_offset(selected: usize, visible: usize, total: usize) -> usize {
    if visible == 0 || total <= visible || selected < visible {
        0
    } else {
        (selected + 1).saturating_sub(visible)
    }
}
