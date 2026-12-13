//! Jobs show maximum rates and amounts set aside, never estimated spend.
use super::{Panel, cu, elapsed};
use crate::AppState;
use ultra_contract::LeaseView;
use ultra_domain::{LeaseState, MilliCu};

pub(super) fn device(job: &LeaseView) -> String {
    format!(
        "{} {}",
        job.accelerator.short_name().trim_start_matches("TPU "),
        job.lane.as_str()
    )
}

pub(super) fn status(job: &LeaseView) -> &'static str {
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

fn maximum_rate(job: &LeaseView) -> MilliCu {
    if job.state.potentially_burning() || job.release_confirmed_wall_s.is_none() {
        job.rate_max_mcu_h
    } else {
        MilliCu::ZERO
    }
}

pub(super) fn rate(job: &LeaseView) -> String {
    cu(maximum_rate(job))
}

pub(super) fn rate_margin(delta: i64) -> String {
    match delta {
        0 => "At limit".to_owned(),
        1.. => format!("{} CU/h below limit", cu(MilliCu(delta))),
        _ => format!("{} CU/h over limit", cu(MilliCu(delta.saturating_abs()))),
    }
}

pub(super) fn status_label(state: &AppState, job: &LeaseView) -> String {
    stop_age(state, job).map_or_else(
        || status(job).to_owned(),
        |age| format!("Stop requested {age}"),
    )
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
        p.indent(
            y + 1,
            format!("{}    {}", device(job), status_label(state, job)),
            t.secondary(),
        );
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
        if p.h() >= 14 || state.snapshot.active_leases.len() == 1 {
            y += 1;
        }
    }
    y
}

// Anchor the two numeric columns to the right edge. Leave room for
// "Start requested" and "A100-80G GPU" even when both jobs are active.
struct Columns {
    job_width: u16,
    project: Option<u16>,
    device: Option<u16>,
    status: u16,
    rate_end: u16,
}

impl Columns {
    fn new(width: u16) -> Self {
        // Minimum row: cursor 2, job 18, status 15, numbers 9 + 12, three gaps of 2.
        let rate_end = width - 14;
        let status = rate_end - 26;
        let device = (width >= 76).then_some(status - 14);
        let project = (width >= 100).then(|| status - 36);
        let job_width = project.or(device).unwrap_or(status) - 4;
        Self {
            job_width,
            project,
            device,
            status,
            rate_end,
        }
    }

    fn headings(&self, p: &mut Panel<'_>, y: u16) {
        let label = p.theme.secondary();
        p.text(y, 2, self.job_width, "Colab jobs", p.theme.heading());
        if let Some(x) = self.project {
            p.text(y, x, 20, "Project", label);
        }
        if let Some(x) = self.device {
            p.text(y, x, 12, "Device", label);
        }
        p.text(y, self.status, 15, "Status", label);
        p.right(y, self.rate_end, 9, "Max. CU/h", label);
        p.right(y, p.w(), 12, "CU set aside", label);
    }

    fn row(&self, p: &mut Panel<'_>, y: u16, job: &LeaseView, selected: bool) {
        let t = p.theme;
        let ink = if selected { t.heading() } else { t.body() };
        if selected {
            p.text(y, 0, 2, t.glyphs.sel_mark, p.focus);
        }
        p.text(y, 2, self.job_width, &job.job_label, ink);
        if let Some(x) = self.project {
            p.text(y, x, 20, &job.owner_id, t.secondary());
        } else {
            p.text(y + 1, 2, 9, "Project", t.secondary());
            let end = if self.device.is_some() {
                p.w()
            } else {
                p.w() - 23
            };
            p.text(y + 1, 11, end - 11, &job.owner_id, t.secondary());
        }
        if let Some(x) = self.device {
            p.text(y, x, 12, device(job), t.body());
        } else {
            p.text(y + 1, p.w() - 21, 9, "Device", t.secondary());
            p.text(y + 1, p.w() - 12, 12, device(job), t.body());
        }
        p.text(y, self.status, 15, status(job), ink);
        p.right(y, self.rate_end, 9, maximum_rate(job).format_cu(), ink);
        p.right(y, p.w(), 12, job.reserved_mcu.format_cu(), ink);
        if selected {
            p.highlight(y, 1 + u16::from(self.project.is_none()));
        }
    }

    fn summary(&self, p: &mut Panel<'_>, mut y: u16, state: &AppState, end: u16) -> u16 {
        let s = &state.snapshot;
        let t = p.theme;
        // Sum the displayed maxima. A missing release can still cause charges.
        let (rate, held) = s.active_leases.iter().fold((0_i64, 0_i64), |(r, h), job| {
            (
                r.saturating_add(maximum_rate(job).0),
                h.saturating_add(job.reserved_mcu.0),
            )
        });
        if s.active_leases.len() > 1 && y < end {
            p.text(y, 2, 10, "Total", t.heading());
            p.right(y, self.rate_end, 9, MilliCu(rate).format_cu(), t.heading());
            p.right(y, p.w(), 12, MilliCu(held).format_cu(), t.heading());
            y += 1;
        }
        if y >= end {
            return y;
        }
        let limit = s.max_combined_rate_mcu_h;
        let delta = limit.0.saturating_sub(rate);
        let margin = rate_margin(delta);
        let ink = if delta < 0 { p.focus } else { t.secondary() };
        p.text(y, 2, 12, "Hourly limit", t.secondary());
        let margin_end = self.rate_end - 10;
        if margin_end >= 48 {
            p.meter(y, 16, margin_end - 42, rate, limit.0, t.body());
        }
        p.right(y, margin_end, margin_end - 15, margin, ink);
        p.right(y, self.rate_end, 9, limit.format_cu(), t.secondary());
        y + 1
    }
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
    let columns = Columns::new(p.w());
    let multiple = s.active_leases.len() > 1;
    let two_lines = columns.project.is_none();
    let step = 1 + u16::from(two_lines);
    // Keep the selected job in place when the detail rows open below the table.
    let base_rows = 1 + step * s.active_leases.len() as u16;
    // The stop age fits on the project line only when the device has a column.
    let separate_age = columns.device.is_none() || columns.project.is_some();
    let age_rows = if separate_age {
        s.active_leases
            .iter()
            .filter(|job| job.state == LeaseState::StopRequested)
            .count() as u16
    } else {
        0
    };
    let content = base_rows + age_rows + 1 + u16::from(multiple);
    let space = p.h().saturating_sub(content + 2);
    let gap = u16::from(space >= 3 && two_lines);
    columns.headings(p, 0);
    let mut y = 1;
    if space >= 2 {
        p.rule(y);
        y += 1;
    }
    let mut selected = None;
    for (i, job) in s.active_leases.iter().enumerate() {
        if i > 0 {
            y += gap;
        }
        let current = Some(&job.lease_id) == state.selected_id.as_ref();
        columns.row(p, y, job, current && multiple);
        if current || !multiple {
            selected = Some(job);
        }
        y += step;
        if let Some(age) = stop_age(state, job)
            && (!separate_age || base_rows + age_rows + 2 <= p.h())
        {
            if columns.device.is_none() {
                p.text(
                    y,
                    2,
                    p.w() - 2,
                    format!("Request recorded {age}."),
                    t.secondary(),
                );
            } else {
                p.text(
                    y - u16::from(!separate_age),
                    columns.status,
                    15,
                    age,
                    t.secondary(),
                );
            }
            y += u16::from(separate_age);
        }
    }
    if space >= 1 {
        p.rule(y);
        y += 1;
    }
    let reserved_rows = if state.show_diagnostics { 2 } else { 0 };
    y = columns.summary(p, y, state, p.h() - reserved_rows);
    if state.show_diagnostics
        && let Some(job) = selected
    {
        y += u16::from(y + 3 <= p.h());
        p.text(y, 2, p.w() - 2, format!("ID  {}", job.lease_id), t.body());
        p.text(
            y + 1,
            2,
            p.w() - 2,
            format!(
                "Time limit {}   Safety margin {}",
                elapsed(job.ttl_s.0),
                elapsed(job.tail_s.0)
            ),
            t.secondary(),
        );
        return;
    }
    if y + 2 <= p.h() {
        let note = if p.w() >= 70 {
            "CU means compute units. The amount set aside can exceed actual use."
        } else {
            "CU means compute units. Actual use can be lower."
        };
        p.text(y + 1, 2, p.w() - 2, note, t.secondary());
    }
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
