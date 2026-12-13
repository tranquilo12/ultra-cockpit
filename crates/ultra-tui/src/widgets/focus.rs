//! Home details and the last record after a disconnect.
use super::{Panel, allowances, checks, cu, elapsed, leases};
use crate::AppState;

pub fn render(p: &mut Panel<'_>, state: &AppState) {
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
            p.line(2, "Last record", t.heading());
            if a.colab_balance_recorded {
                p.indent(
                    3,
                    format!("Colab balance   {} CU", cu(a.colab_available_mcu)),
                    t.body(),
                );
            }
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
    if y + 3 <= p.h() {
        allowances::balance(p, state, y);
    }
}
