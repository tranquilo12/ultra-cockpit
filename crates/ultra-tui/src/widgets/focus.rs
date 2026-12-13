//! Home details and the last record after a disconnect.
use super::{Panel, PanelSpec, allowances, checks, cu, elapsed, leases};
use crate::AppState;
use ratatui::layout::Rect;
use ultra_contract::AdmissionBannerState;

fn render_body(p: &mut Panel<'_>, state: &AppState, framed: bool) {
    let s = &state.snapshot;
    let t = p.theme;
    let a = &s.allowances;
    if state.offline() {
        p.indent(
            0,
            if a.colab_balance_recorded {
                format!("Balance age at last contact   {}", elapsed(s.ledger_age_s))
            } else {
                "No balance on record".into()
            },
            t.secondary(),
        );
        if state.show_diagnostics {
            let mut y = 2u16;
            if !framed {
                p.line(y, "Last record", t.heading());
                y += 1;
            }
            if a.colab_balance_recorded {
                p.indent(
                    y,
                    format!("Colab balance   {} CU", cu(a.colab_available_mcu)),
                    t.body(),
                );
                y += 1;
            }
            p.indent(y, checks::summary(state), t.body());
            p.indent(
                y + 1,
                "The record cannot confirm current charges.",
                t.secondary(),
            );
        }
        return;
    }

    let y = leases::home(p, state);
    if y + 3 <= p.h() {
        allowances::balance(p, state, y);
    }
}

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    if p.h() < 10 {
        render_body(p, state, false);
        return;
    }
    let title = if state.offline() {
        "Last record"
    } else {
        "Home details"
    };
    let right = if state.offline() {
        "OFFLINE"
    } else {
        "Esc Back"
    };
    let box_h = p.h().saturating_sub(u16::from(p.h() >= 24));
    let rect = Rect::new(p.area.x, p.area.y, p.w(), box_h);
    let inner = p.panel_box(
        rect,
        &PanelSpec {
            title,
            right_title: Some(right),
            badge_left: Some("Esc Back"),
            focused: true,
            alert: if state.offline() {
                Some(AdmissionBannerState::Blocked)
            } else {
                None
            },
            emergency: state.is_emergency_active(),
            ..PanelSpec::default()
        },
    );
    p.with_area(inner, |p| render_body(p, state, true));
}
