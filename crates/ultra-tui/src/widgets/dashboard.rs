//! A single snapshot drives every section. The meter scale is the configured
//! limit. Never compute a usage percentage from a balance or a reservation.
use super::{Panel, checks, cu, elapsed, header, leases, leases::format_int};
use crate::AppState;
use ultra_contract::{AdmissionBannerState, DoctorReport, GateStatus, SocketEvidenceState};

fn section(p: &mut Panel<'_>, y: u16, title: &str, suffix: &str) {
    let t = p.theme;
    let x = title.len() as u16 + 1;
    let end = p.w().saturating_sub(suffix.len() as u16);
    p.text(y, 0, x, title, t.heading());
    let len = end.saturating_sub(x + 1);
    p.text(y, x, len, t.glyphs.h_rule.repeat(len as usize), t.rule());
    p.right(y, p.w(), p.w() - x, suffix, t.secondary());
}

pub(super) fn mac_summary(doctor: &DoctorReport) -> String {
    let count = doctor.checks.len();
    if count == 0 {
        return "Mac not checked".into();
    }
    let passed = doctor.checks.iter().filter(|c| c.ok).count();
    format!("Mac {passed}/{count} passed")
}

fn headline(p: &mut Panel<'_>, state: &AppState, y: u16) -> u16 {
    let msg = header::notice(state);
    let busy = state.snapshot.active_leases.len() >= 2;
    let title = match state.admission().0 {
        AdmissionBannerState::Allow if busy => "Devices busy",
        AdmissionBannerState::Allow => "Ready",
        AdmissionBannerState::Hold => "New jobs paused",
        AdmissionBannerState::Blocked => "New jobs must wait",
    };
    let action = if msg.check && !state.snapshot.allowances.colab_balance_recorded {
        "No balance yet. Check Colab setup."
    } else if msg.check {
        "One or more checks need attention."
    } else if state.admission().0 == AdmissionBannerState::Allow && busy {
        "Wait for a free device before the next job."
    } else {
        &msg.action
    };
    p.text(y, 0, 2, p.theme.glyphs.sel_mark, p.focus);
    p.text(y, 2, 19, title, p.focus);
    let x = if title.len() <= 15 && action.len() + 19 <= p.w() as usize {
        19
    } else if action.len() + 21 <= p.w() as usize {
        21
    } else {
        3
    };
    let next = y + u16::from(x == 3);
    p.text(next, x, p.w() - x, action, p.theme.heading());
    // Keep the financial warning visible, even in twelve terminal rows.
    if !msg.check && state.admission().0 != AdmissionBannerState::Allow {
        let start = x + action.len() as u16 + 1;
        if start + msg.reason.len() as u16 <= p.w() {
            p.text(next, start, p.w() - start, msg.reason, p.theme.body());
        } else if next == y {
            let left = if msg.reason.len() + x as usize <= p.w() as usize {
                x
            } else {
                3
            };
            p.text(y + 1, left, p.w() - left, &msg.reason, p.theme.body());
            return y + 2;
        }
    }
    next + 1
}

fn jobs(p: &mut Panel<'_>, state: &AppState, y: u16, rows: u16) {
    let s = &state.snapshot;
    let t = p.theme;
    let rates = format!(
        "{} / {} CU/h",
        cu(s.combined_rate_mcu_h),
        cu(s.max_combined_rate_mcu_h)
    );
    let rate_label = if s.combined_rate_mcu_h > s.max_combined_rate_mcu_h {
        "Over limit"
    } else {
        "Max rate"
    };
    section(p, y, "Colab jobs", &format!("{rate_label}  {rates}"));
    let count = s.active_leases.len();
    let first = y + 1 + u16::from(rows >= 7);
    if count == 0 {
        p.line(first, "No jobs in the local record.", t.body());
        p.line(
            first + 1,
            "Open Jobs to compare device rates.",
            t.secondary(),
        );

        return;
    }
    let step = if rows >= 7 { 3 } else { 2 };
    for (i, job) in s.active_leases.iter().take(2).enumerate() {
        let row = first + i as u16 * step;
        let status = leases::status_label(state, job);
        p.text(row, 0, 13, leases::device(job), t.heading());
        let status_width = p.w() - if count > 1 { 27 } else { 14 };
        let status = if status.len() > status_width as usize {
            leases::status(job)
        } else {
            &status
        };
        p.text(row, 14, status_width, status, t.body());
        if count > 1 {
            p.right(
                row,
                p.w(),
                13,
                format!("{} CU/h", leases::rate(job)),
                t.body(),
            );
        }
        p.line(
            row + 1,
            format!("{}  /  {}", job.owner_id, job.job_label),
            t.secondary(),
        );
        if count == 1 {
            if job.state.potentially_burning() || job.release_confirmed_wall_s.is_none() {
                p.line(
                    row + 2,
                    format!("Up to {} compute units per hour", leases::rate(job)),
                    t.body(),
                );
                p.line(
                    row + 3,
                    format!("{} CU set aside for this job", cu(job.reserved_mcu)),
                    t.secondary(),
                );
            } else {
                p.line(row + 2, "Final charges need a new balance.", t.secondary());
            }
        }
    }
}

fn balance_label(state: &AppState) -> String {
    let a = &state.snapshot.allowances;
    if a.colab_balance_recorded {
        format!(
            "{} CU left    {} CU reserve",
            cu(a.colab_available_mcu),
            cu(a.colab_floor_mcu)
        )
    } else {
        "No balance on record".into()
    }
}

fn budget(p: &mut Panel<'_>, state: &AppState, y: u16, rows: u16) {
    let t = p.theme;
    let a = &state.snapshot.allowances;
    section(p, y, "Budget", "Recorded / limit");
    let first = y + 1 + u16::from(rows >= 7);
    let balance = balance_label(state);
    p.text(first, 0, 10, "Colab", t.heading());
    p.right(first, p.w(), p.w() - 10, balance, t.body());
    let entries = [
        (
            "Cloud",
            a.gcp_spent_uusd.0,
            a.gcp_active_cap_uusd.0,
            a.gcp_spent_uusd.format_usd(),
            a.gcp_active_cap_uusd.format_usd(),
        ),
        (
            "Video",
            a.flow_video_used.0,
            a.flow_video_cap.0,
            format_int(a.flow_video_used.0),
            format_int(a.flow_video_cap.0),
        ),
        (
            "Music",
            a.flow_music_used.0,
            a.flow_music_cap.0,
            format_int(a.flow_music_used.0),
            format_int(a.flow_music_cap.0),
        ),
    ];
    for (i, (name, value, limit, label, cap)) in entries.into_iter().enumerate() {
        let line = first + 1 + i as u16;
        p.text(line, 0, 8, name, t.body());
        let width = p.w() - 30;
        if value > 0 || state.demo {
            p.meter(line, 9, width, value, limit, t.body());
        } else {
            p.text(line, 9, width, "No entries", t.secondary());
        }
        p.right(line, p.w(), 20, format!("{label} / {cap}"), t.body());
    }
    if rows >= 7 {
        p.line(
            first + 4,
            if state.demo {
                "Video and music use credits."
            } else {
                "Local records only. Cloud includes holds."
            },
            t.secondary(),
        );
    }
}

fn checks_summary(p: &mut Panel<'_>, state: &AppState, y: u16, rows: u16) {
    let t = p.theme;
    let s = &state.snapshot;
    let heading = if p.w() < 45 {
        "Next job"
    } else {
        "Before the next job"
    };
    section(p, y, heading, &checks::summary(state));
    let first = y + 1 + u16::from(rows >= 6);
    if !s.gates.is_empty() && s.gates.iter().all(|g| g.status == GateStatus::Pending) {
        p.line(first, "No Colab checks on record.", t.heading());
        p.line(
            first + 1,
            "Press 2 to see the required checks.",
            t.secondary(),
        );
    } else if let Some(g) = s.gates.iter().find(|g| g.status != GateStatus::Pass) {
        p.line(first, checks::action(g), t.heading());
        p.line(first + 1, checks::reason(g), t.secondary());
    } else if !state.complete_checks() {
        p.line(first, "Some check results are missing.", t.body());
    } else if !s.allowances.colab_balance_recorded {
        p.line(first, "Record the Colab balance.", t.body());
    } else {
        let message = if s.combined_rate_mcu_h > s.max_combined_rate_mcu_h {
            "The jobs exceed the hourly limit."
        } else if s.active_leases.len() >= 2 {
            "No free device for a third job."
        } else if s.settlement.awaiting_balance_refresh {
            "The last balance predates the release."
        } else {
            "All required checks passed."
        };
        p.line(first, message, t.body());
        p.line(
            first + 1,
            format!("Last balance check   {} ago", elapsed(s.ledger_age_s)),
            t.secondary(),
        );
    }
    let network = match s.colab_socket_evidence {
        SocketEvidenceState::Pass => "Checked",
        SocketEvidenceState::Stale => "Out of date",
        SocketEvidenceState::Unknown => "Unknown",
        SocketEvidenceState::Violation => "Failed",
    };
    if first + 2 >= y + rows {
        return;
    }
    p.line(
        first + 2,
        format!("{}  Colab network {network}", mac_summary(&s.doctor)),
        t.secondary(),
    );
    if first + 3 < y + rows
        && !show_mac_checks(state)
        && let Some(c) = s.doctor.checks.iter().find(|c| !c.ok)
    {
        p.line(first + 3, mac_issue(c), t.body());
    }
}

fn mac_issue(c: &ultra_contract::DoctorCheckView) -> &str {
    match c.check_id.as_str() {
        "litellm-loopback" => "Check the LiteLLM port configuration.",
        _ => &c.summary,
    }
}

/// The same Mac checks are available even before the first ledger read.
pub(super) fn mac_checks(p: &mut Panel<'_>, report: &DoctorReport, y: u16, rows: u16) {
    if rows == 0 {
        return;
    }
    let t = p.theme;
    let mut row = y;
    for c in report.checks.iter().filter(|c| !c.ok).take(2) {
        p.line(row, mac_issue(c), p.focus);
        row += 1;
        if row == y + rows {
            return;
        }
    }
    for (key, label) in [
        ("credentials", "Credential folders"),
        ("network", "Network"),
        ("toolchain", "Local tools"),
    ] {
        let checks = report.checks.iter().filter(|c| c.category == key);
        let count = checks.clone().count();
        if count == 0 {
            continue;
        }
        let passed = checks.filter(|c| c.ok).count();
        p.text(row, 0, 20, label, t.body());
        p.text(row, 22, 18, format!("{passed} of {count} passed"), t.body());
        row += 1;
        if row == y + rows {
            return;
        }
    }
}

fn show_mac_checks(state: &AppState) -> bool {
    let s = &state.snapshot;
    // The database creates its first audit event before it has any job data.
    !s.doctor.checks.is_empty()
        && (s.recent_events.is_empty()
            || (!s.allowances.colab_balance_recorded
                && s.active_leases.is_empty()
                && s.gates.iter().all(|g| g.status == GateStatus::Pending)))
}

fn activity(p: &mut Panel<'_>, state: &AppState, y: u16, rows: u16) {
    let t = p.theme;
    let s = &state.snapshot;
    let start = 1 + u16::from(rows >= 6);
    if show_mac_checks(state) {
        section(p, y, "Mac checks", "4 Details");
        mac_checks(p, &s.doctor, y + start, rows - start);
        return;
    }
    section(
        p,
        y,
        "Recent activity",
        if p.w() < 45 {
            "Age / event"
        } else {
            "w History"
        },
    );
    if s.recent_events.is_empty() {
        p.line(y + start, "No events on record.", t.secondary());
    }
    for (i, event) in s
        .recent_events
        .iter()
        .take((rows - start) as usize)
        .enumerate()
    {
        let row = y + start + i as u16;
        let age = elapsed(s.captured_wall_s.saturating_sub(event.wall_s).max(0) as u64);
        let offset = if p.w() < 45 { 9 } else { 14 };
        if offset == 9 {
            p.right(row, 7, 7, age, t.secondary());
        } else {
            p.right(row, 8, 8, age, t.secondary());
            p.text(row, 9, 3, "ago", t.secondary());
        }
        p.text(row, offset, p.w() - offset, &event.summary, t.body());
    }
}

fn wide(p: &mut Panel<'_>, state: &AppState, top: u16, end: u16) {
    let full = p.area;
    let gap = match full.width {
        0..=91 => 2,
        92..=111 => 3,
        _ => 6,
    };
    // The two headings with their counts need at least 42 and 40 cells.
    let left = ((full.width - gap) / 2).max(42);
    let room = end - top;
    let upper = match room {
        0..=10 => 5,
        11 => 5,
        12..=13 => 6,
        _ => 7,
    };
    let lower = top + upper + u16::from(room >= 10) + u16::from(room >= 17);
    p.area.width = left;
    jobs(p, state, top, upper);
    checks_summary(p, state, lower, end - lower);
    p.area.x += left + gap;
    p.area.width = full.width - left - gap;
    budget(p, state, top, upper);
    activity(p, state, lower, end - lower);
    p.area = full;
}

fn narrow(p: &mut Panel<'_>, state: &AppState, top: u16, end: u16) {
    let s = &state.snapshot;
    let a = &s.allowances;
    let t = p.theme;
    let room = end - top;
    if room >= 14 {
        jobs(p, state, top, 5);
        budget(p, state, top + 5, 5);
        checks_summary(p, state, top + 10, 4);
        if room >= 16 {
            activity(p, state, top + 14, room - 14);
        }
        return;
    }
    let mut y = top;
    if s.active_leases.is_empty() {
        p.line(y, "Colab jobs    No jobs in the local record.", t.body());
        y += 1;
    }
    for job in s.active_leases.iter().take(2) {
        let status = leases::status_label(state, job);
        p.text(y, 0, 14, leases::device(job), t.heading());
        p.text(y, 14, 26, status, t.body());
        if s.active_leases.len() > 1 {
            p.right(
                y,
                p.w(),
                19,
                format!("{} CU/h", leases::rate(job)),
                t.body(),
            );
        }
        p.line(
            y + 1,
            format!("{}  /  {}", job.owner_id, job.job_label),
            t.secondary(),
        );
        y += 2;
        if s.active_leases.len() == 1 && job.state.potentially_burning() {
            p.line(
                y,
                format!("Up to {} compute units per hour", leases::rate(job)),
                t.body(),
            );
            y += 1;
        }
    }
    let balance = balance_label(state);
    p.line(y, format!("Colab    {balance}"), t.heading());
    p.line(
        y + 1,
        format!(
            "Recorded    Cloud {}    Video {}    Music {}",
            a.gcp_spent_uusd.format_usd(),
            format_int(a.flow_video_used.0),
            format_int(a.flow_music_used.0)
        ),
        t.body(),
    );
    y += 2;
    checks_summary(p, state, y, (end - y).min(4));
    if y + 6 <= end {
        activity(p, state, y + 4, end - y - 4);
    }
}

pub(super) fn render(p: &mut Panel<'_>, state: &AppState, height: u16) {
    let next = headline(p, state, if height >= 18 { 2 } else { 1 });
    let top = next + u16::from(height >= 16 || (height == 15 && next == 2));
    if p.w() >= 84 {
        wide(p, state, top, p.h());
    } else {
        narrow(p, state, top, p.h());
    }
}
