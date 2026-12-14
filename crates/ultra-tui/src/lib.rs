//! Edward Tufte Ratatui TUI for Google AI Ultra 5x.
//!
//! Pure presentation layer: ZERO SQLite, ZERO HTTP, ZERO credentials, ZERO blocking I/O.
//! Consumes immutable `CockpitSnapshot` structs and emits typed `UiAction` commands.

pub mod export;
pub mod fixtures;
pub mod input;
pub mod layout;
pub mod sanitize;
pub mod state;
pub mod theme;
pub mod widgets;

pub use export::buffer_to_html_preview;
pub use input::{UiAction, handle_key_event};
pub use layout::{LayoutMode, choose_layout_mode};
pub use sanitize::{sanitize_terminal_text, truncate_cells};
pub use state::{AppState, FrozenKillTarget, InspectorTab, KillFlowState};
pub use theme::{GlyphSet, Palette, Theme, ThemeName, ThemeProfile};
pub use widgets::{
    PanelSpec, VizStyle, draw, paint_backdrop, render_arc_gauge, render_braille_history,
    render_history, render_panel, render_track_meter,
};

#[cfg(test)]
mod live_tests {
    use ratatui::{Terminal, backend::TestBackend};
    use ultra_contract::{
        AgyQuotaBucketView, AgyQuotaView, ColabApiStatusView, GcpBillingView, GcpServiceSpendView,
        LiveServiceProbeView,
    };
    use ultra_domain::MicroUsd;

    use super::*;

    fn row_strings(buf: &ratatui::buffer::Buffer) -> String {
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_live_telemetry_with_honest_unrecorded_colab_balance() {
        let mut state = fixtures::fixture_empty_ledger();
        state.snapshot.allowances.colab_balance_recorded = false;
        state.snapshot.allowances.gcp_spent_uusd = MicroUsd(1_201_579);
        state.snapshot.allowances.coding_window_label = "Gemini 93% 5h · 87% 7d | 3P 100%".into();
        state.snapshot.agy_quota = Some(AgyQuotaView {
            observed_wall_s: Some(state.snapshot.captured_wall_s),
            cli_version: "1.5.30".into(),
            ok: true,
            summary_label: "Gemini 93% 5h · 87% 7d | 3P 100%".into(),
            buckets: vec![AgyQuotaBucketView {
                id: "gemini-5h".into(),
                group: "Gemini Models".into(),
                window: "5h".into(),
                remaining_pct: 93,
                reset_iso: None,
            }],
            error: None,
        });
        state.snapshot.gcp_billing = Some(GcpBillingView {
            observed_wall_s: Some(state.snapshot.captured_wall_s),
            invoice_month: "202612".into(),
            latest_export_time: Some("2026-12-13 08:10:15".into()),
            gross_uusd: MicroUsd(1_201_579),
            credits_uusd: -1_202_006,
            net_uusd: -427,
            hourly_gross_uusd: MicroUsd::ZERO,
            source_label: "BigQuery export".into(),
            top_services: vec![GcpServiceSpendView {
                service_name: "Artifact Registry".into(),
                project_id: "my-ai-searcher-1681174227601".into(),
                gross_uusd: MicroUsd(1_182_535),
                credits_uusd: -1_182_961,
            }],
            error: None,
        });
        state.snapshot.local_services = vec![
            LiveServiceProbeView {
                service_id: "mlx-dspark".into(),
                label: "MLX Local (T0)".into(),
                endpoint: "127.0.0.1:18128/v1/models".into(),
                ok: true,
                status_text: "Inkling-2-Mini (dflash)".into(),
                detail: "replicas=1 precision=qvgo8".into(),
                latency_ms: Some(4),
                checked_wall_s: state.snapshot.captured_wall_s,
            },
            LiveServiceProbeView {
                service_id: "litellm-proxy".into(),
                label: "LiteLLM Proxy".into(),
                endpoint: "127.0.0.1:4001/health/readiness".into(),
                ok: true,
                status_text: "healthy (db connected)".into(),
                detail: "HTTP 200".into(),
                latency_ms: Some(3),
                checked_wall_s: state.snapshot.captured_wall_s,
            },
        ];
        state.snapshot.colab_api = Some(ColabApiStatusView {
            project_id: "my-ai-searcher-1681174227601".into(),
            colaboratory_enabled: false,
            notebook_enabled: false,
            billing_budgets_enabled: false,
            colab_cli_installed: false,
            checked_wall_s: Some(state.snapshot.captured_wall_s),
            summary: "APIs disabled".into(),
            live_rate_mcu_h: None,
            active_assignments: None,
        });

        let theme = Theme::from_name(ThemeName::TokyoNight, false);
        for (w, h) in [(120, 36), (88, 22)] {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| draw(f, &state, &theme)).unwrap();
            let txt = row_strings(term.backend().buffer());
            assert!(
                txt.contains("No balance on record"),
                "must stay honest on Colab:\n{txt}"
            );
            assert!(txt.contains("$1.20"), "must render live BQ spend:\n{txt}");
            if w >= 120 {
                assert!(
                    txt.contains("Gemini 93% 5h"),
                    "must render live Agy window:\n{txt}"
                );
                assert!(
                    txt.contains("2/2 up (mlx, litellm)"),
                    "must render local services:\n{txt}"
                );
            }
        }
    }
}
