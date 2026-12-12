//! The first screen answers what to do now and what can prevent the next job.
use super::{Panel, allowances, checks, cu, elapsed, leases};
use crate::AppState;
use ultra_contract::GateStatus;

pub fn render(p: &mut Panel<'_>, state: &AppState, check_is_primary: bool) {
    let s = &state.snapshot;
    let t = p.theme;
    let a = &s.allowances;
    if state.offline() {
        p.indent(
            0,
            format!("Balance age at last contact   {}", elapsed(s.ledger_age_s)),
            t.secondary(),
        );
        if state.show_diagnostics {
            p.line(2, "Last record", t.heading());
            p.indent(
                3,
                format!("Colab balance   {} CU", cu(a.colab_available_mcu)),
                t.body(),
            );
            p.indent(4, checks::summary(state), t.body());
            p.indent(
                5,
                "The record cannot confirm current charges.",
                t.secondary(),
            );
        }
        return;
    }

    let y = leases::home(p, state);
    if state.show_diagnostics {
        if y + 3 <= p.h() {
            allowances::balance(p, state, y);
        }
        return;
    }

    let issue = s.gates.iter().find(|g| g.status != GateStatus::Pass);
    if check_is_primary {
        p.indent(
            y,
            format!("New jobs must wait.   {}", checks::summary(state)),
            t.body(),
        );
    } else if !s.active_leases.is_empty()
        && let Some(g) = issue
    {
        p.indent(y, "Before the next job", t.heading());
        p.text(y, 26, p.w() - 26, checks::summary(state), t.secondary());
        p.indent(y + 1, checks::action(g), t.body());
        p.indent(y + 2, checks::reason(g), t.secondary());
    } else if s.active_leases.is_empty() {
        p.indent(y, checks::summary(state), t.secondary());
        if issue.is_none() {
            p.indent(y + 2, "Colab balance", t.heading());
            p.indent(
                y + 3,
                format!(
                    "{} compute units left    {} in reserve",
                    cu(a.colab_available_mcu),
                    cu(a.colab_floor_mcu)
                ),
                t.body(),
            );
            p.indent(
                y + 4,
                format!("Last balance check   {} ago", elapsed(s.ledger_age_s)),
                t.secondary(),
            );
        }
    }
}
