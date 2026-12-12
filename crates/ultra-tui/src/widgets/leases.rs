//! Jobs show maximum rates and amounts set aside, never estimated spend.
use super::{Panel, cu, elapsed};
use crate::AppState;
use ultra_contract::LeaseView;
use ultra_domain::LeaseState;

pub(super) fn device(job: &LeaseView) -> String {
    format!(
        "{} {}",
        job.accelerator.short_name().trim_start_matches("TPU "),
        job.lane.as_str()
    )
}

fn status(job: &LeaseView) -> &'static str {
    match job.state {
        LeaseState::Reserved => "Reserved",
        LeaseState::Starting => "Start requested",
        LeaseState::Active => "Active",
        LeaseState::Unknown => "Status unknown",
        LeaseState::StopRequested => "Stop requested",
        _ if job.release_confirmed_wall_s.is_none() => "Status unknown",
        _ => "Released",
    }
}

/// The lease start time cannot tell us when the operator requested a stop.
fn stop_age(state: &AppState, job: &LeaseView) -> Option<String> {
    if job.state != LeaseState::StopRequested {
        return None;
    }
    let s = &state.snapshot;
    let requested = s
        .outbox_pending
        .iter()
        .filter(|e| {
            e.lease_id == job.lease_id
                && matches!(
                    e.effect_kind.as_str(),
                    "UNASSIGN_RUNTIME" | "EMERGENCY_KILL"
                )
        })
        .map(|e| e.created_wall_s)
        .max()?;
    let seconds = u64::try_from(s.captured_wall_s.checked_sub(requested)?).ok()?;
    Some(format!("{} ago", elapsed(seconds)))
}

fn rate(job: &LeaseView) -> String {
    if job.state.potentially_burning() || job.release_confirmed_wall_s.is_none() {
        cu(job.rate_max_mcu_h)
    } else {
        "0".into()
    }
}

pub(super) fn home(p: &mut Panel<'_>, state: &AppState) -> u16 {
    let t = p.theme;
    let mut y = 0;
    for job in &state.snapshot.active_leases {
        p.indent(
            y,
            format!("{}  /  {}", job.owner_id, job.job_label),
            t.heading(),
        );
        let label = stop_age(state, job).map_or_else(
            || status(job).to_owned(),
            |age| format!("Stop requested {age}"),
        );
        p.indent(y + 1, format!("{}    {label}", device(job)), t.secondary());
        if state.show_diagnostics {
            p.indent(
                y + 2,
                format!("ID  {}    {} CU/h", job.lease_id, rate(job)),
                t.body(),
            );
            p.indent(
                y + 3,
                format!("{} CU set aside for this job", cu(job.reserved_mcu)),
                t.body(),
            );
            y += 4;
        } else {
            if job.state.potentially_burning() || job.release_confirmed_wall_s.is_none() {
                p.indent(
                    y + 2,
                    format!("Up to {} compute units per hour", rate(job)),
                    t.body(),
                );
                y += 1;
            }
            y += 2;
        }
        if p.h() >= 14 || state.snapshot.active_leases.len() == 1 {
            y += 1;
        }
    }
    y
}

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    let t = p.theme;
    let s = &state.snapshot;
    if state.offline() {
        p.line(0, "Live job details are unavailable.", t.secondary());
        return;
    }
    if s.active_leases.is_empty() {
        p.line(0, "No current Colab jobs.", t.heading());
        p.line(2, "p Compare GPU rates without a new job.", t.secondary());
        return;
    }
    let wide = p.w() >= 78;
    let gap = u16::from(p.h() >= 13);
    let cols = if wide { (39, 60, 78) } else { (33, 47, 62) };
    p.text(0, 3, 26, "Colab jobs", t.heading());
    p.right(0, cols.1, 15, "Max. CU/h", t.secondary());
    p.right(0, cols.2, 14, "CU set aside", t.secondary());
    let mut y = 1 + gap;
    for job in &s.active_leases {
        let selected = Some(&job.lease_id) == state.selected_id.as_ref();
        let ink = if selected { t.heading() } else { t.body() };
        if selected && s.active_leases.len() > 1 {
            p.text(y, 0, 2, t.glyphs.sel_mark, p.focus);
        }
        p.text(y, 3, cols.0 - 3, &job.job_label, ink);
        p.right(y, cols.1, 14, rate(job), ink);
        p.right(y, cols.2, 14, cu(job.reserved_mcu), ink);
        p.text(y + 1, 3, 25, &job.owner_id, t.secondary());
        p.text(y + 1, 29, 14, device(job), t.secondary());
        p.text(y + 1, 44, p.w() - 44, status(job), t.body());
        y += 2;
        if selected && state.show_diagnostics {
            p.indent(y, format!("ID  {}", job.lease_id), t.body());
            p.indent(
                y + 1,
                format!(
                    "Time limit {}   Safety margin {}",
                    elapsed(job.ttl_s.0),
                    elapsed(job.tail_s.0)
                ),
                t.secondary(),
            );
            y += 2;
        } else if let Some(age) = stop_age(state, job) {
            p.indent(y, format!("Request recorded {age}."), t.body());
            y += 1;
        }
        y += gap;
    }
    p.indent(
        y,
        "CU means compute units. Rates show the hourly maximum.",
        t.secondary(),
    );
    p.indent(
        y + 1,
        "Units set aside can exceed actual use.",
        t.secondary(),
    );
}

pub fn format_int(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut result = String::with_capacity(16);
    if n < 0 {
        result.push('-');
    }
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            result.push(',');
        }
        result.push(digit);
    }
    result
}
