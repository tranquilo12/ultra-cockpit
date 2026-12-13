//! Jobs show maximum rates and amounts set aside, never estimated spend.
use super::{Panel, PanelSpec, VizStyle, cu, elapsed, orbit_viz};
use crate::AppState;
use ratatui::layout::Rect;
use ultra_contract::{AdmissionBannerState, LeaseView};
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

fn status_style(p: &Panel<'_>, job: &LeaseView, selected: bool) -> ratatui::style::Style {
    let t = p.theme;
    if t.is_mono() {
        return if selected { t.heading() } else { t.body() };
    }
    match job.state {
        LeaseState::Active => t.good(),
        LeaseState::Unknown => t.danger(),
        LeaseState::StopRequested | LeaseState::Starting | LeaseState::Reserved => t.hold(),
        _ if job.release_confirmed_wall_s.is_none() => t.danger(),
        _ => t.secondary(),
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
        if p.h() >= 14 || (state.snapshot.active_leases.len() == 1 && p.h() >= 9) {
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
        let tight = width < 78;
        let rate_end = if tight { width - 13 } else { width - 14 };
        let status = if tight {
            rate_end - 25
        } else {
            rate_end - 26
        };
        let device = (width >= 74).then_some(status - 14);
        let project = (width >= 98).then(|| status - 36);
        let job_width = project
            .or(device)
            .unwrap_or(status)
            .saturating_sub(if width >= 62 { 4 } else { 3 });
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
        p.text(y, self.status, 15, status(job), status_style(p, job, selected));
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
        let ratio = if limit.0 > 0 {
            (rate.max(0) as f64 / limit.0 as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let margin = rate_margin(delta);
        let ink = if delta < 0 {
            t.danger()
        } else if ratio >= 0.85 {
            t.hold()
        } else if !t.is_mono() {
            t.good()
        } else {
            t.secondary()
        };
        let bar_style = if delta < 0 {
            t.danger()
        } else {
            p.usage_style(ratio)
        };
        p.text(y, 2, 12, "Hourly limit", t.secondary());
        let margin_end = self.rate_end - 10;
        if margin_end >= 48 {
            p.track_meter(
                y,
                16,
                margin_end - 42,
                rate,
                limit.0,
                None,
                bar_style,
                state.viz_style,
            );
        }
        p.right(y, margin_end, margin_end - 15, &margin, ink);
        p.right(y, self.rate_end, 9, limit.format_cu(), t.secondary());
        y + 1
    }
}

fn render_table(p: &mut Panel<'_>, state: &AppState) {
    let t = p.theme;
    let s = &state.snapshot;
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
    y = columns.summary(p, y, state, p.h().saturating_sub(reserved_rows));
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

fn render_rate_telemetry(p: &mut Panel<'_>, state: &AppState, rect: Rect) {
    let s = &state.snapshot;
    let t = p.theme;
    let rate = s.combined_rate_mcu_h.0;
    let limit = s.max_combined_rate_mcu_h.0.max(1);
    let ratio = (rate.max(0) as f64 / limit as f64).clamp(0.0, 1.0);
    let held: i64 = s.active_leases.iter().map(|j| j.reserved_mcu.0).sum();
    let right = format!("{} / {} CU/h", cu(s.combined_rate_mcu_h), cu(s.max_combined_rate_mcu_h));
    let inner = p.panel_box(
        rect,
        &PanelSpec {
            title: "Rate ceiling & headroom",
            right_title: Some(&right),
            alert: if rate > limit {
                Some(AdmissionBannerState::Blocked)
            } else {
                None
            },
            emergency: state.is_emergency_active(),
            ..PanelSpec::default()
        },
    );
    p.with_area(inner, |p| {
        if state.viz_style == VizStyle::ArcBraille && !t.glyphs.ascii_only && p.h() >= 4 && p.w() >= 48
        {
            let pct = format!("{}%", (ratio * 100.0).round() as u64);
            orbit_viz::render_arc_gauge(
                p.buf,
                Rect::new(p.area.x, p.area.y, 18, 4),
                "Rate",
                ratio,
                &pct,
                None,
                t,
            );
            let rx = 20u16;
            let rw = p.w().saturating_sub(rx);
            let delta = limit.saturating_sub(rate);
            p.text(0, rx, rw, "Combined lane ceiling", t.heading());
            p.track_meter(
                1,
                rx,
                rw,
                rate,
                limit,
                None,
                if delta < 0 { t.danger() } else { p.usage_style(ratio) },
                state.viz_style,
            );
            p.text(
                2,
                rx,
                rw,
                format!(
                    "Headroom: {}   Set aside: {} CU",
                    rate_margin(delta),
                    cu(MilliCu(held))
                ),
                t.secondary(),
            );
            if p.h() >= 4 {
                p.text(
                    3,
                    rx,
                    rw,
                    "Press p to preview GPU combinations without changing jobs.",
                    t.secondary(),
                );
            }
        } else {
            let delta = limit.saturating_sub(rate);
            let bar_style = if delta < 0 { t.danger() } else { p.usage_style(ratio) };
            p.track_meter(0, 0, p.w(), rate, limit, None, bar_style, state.viz_style);
            if p.h() >= 2 {
                p.text(
                    1,
                    0,
                    p.w(),
                    format!(
                        "Headroom: {}   Set aside: {} CU",
                        rate_margin(delta),
                        cu(MilliCu(held))
                    ),
                    t.secondary(),
                );
            }
        }
    });
}

pub fn render(p: &mut Panel<'_>, state: &AppState) {
    let t = p.theme;
    let s = &state.snapshot;
    let use_frame = p.h() >= 11;

    if state.offline() {
        if use_frame {
            let rect = Rect::new(p.area.x, p.area.y, p.w(), p.h().min(5));
            let inner = p.panel_box(
                rect,
                &PanelSpec {
                    title: "Colab jobs",
                    right_title: Some("OFFLINE"),
                    alert: Some(AdmissionBannerState::Blocked),
                    emergency: true,
                    ..PanelSpec::default()
                },
            );
            p.with_area(inner, |p| {
                p.line(0, "Live job details are unavailable.", t.secondary());
            });
        } else {
            p.line(0, "Live job details are unavailable.", t.secondary());
        }
        return;
    }

    if s.active_leases.is_empty() {
        if use_frame {
            let rect = Rect::new(p.area.x, p.area.y, p.w(), p.h().min(6));
            let inner = p.panel_box(
                rect,
                &PanelSpec {
                    title: "Colab jobs",
                    right_title: Some("0 active"),
                    badge_left: Some("[p] Preview GPU rates"),
                    focused: true,
                    emergency: state.is_emergency_active(),
                    ..PanelSpec::default()
                },
            );
            p.with_area(inner, |p| {
                p.line(0, "No current Colab jobs.", t.heading());
                p.line(2, "p Compare GPU rates without a new job.", t.secondary());
            });
        } else {
            p.line(0, "No current Colab jobs.", t.heading());
            p.line(2, "p Compare GPU rates without a new job.", t.secondary());
        }
        return;
    }

    if !use_frame {
        render_table(p, state);
        return;
    }

    let alert = if s.combined_rate_mcu_h > s.max_combined_rate_mcu_h
        || s.active_leases
            .iter()
            .any(|l| l.state == LeaseState::Unknown)
    {
        Some(AdmissionBannerState::Blocked)
    } else if s
        .active_leases
        .iter()
        .any(|l| l.state == LeaseState::StopRequested)
    {
        Some(AdmissionBannerState::Hold)
    } else {
        None
    };

    let sep = t.glyphs.sep_dot;
    let right_title = format!(
        "{} {} {} / {} CU/h",
        if s.active_leases.len() == 1 {
            "1 job".to_owned()
        } else {
            format!("{} jobs", s.active_leases.len())
        },
        sep,
        cu(s.combined_rate_mcu_h),
        cu(s.max_combined_rate_mcu_h)
    );
    let badge_left = format!("[j/k] Select {sep} [i] Details {sep} [p] GPU rates");

    let show_telemetry = p.h() >= 22;
    let table_h = if show_telemetry {
        p.h().saturating_sub(6)
    } else {
        p.h()
    };

    let table_rect = Rect::new(p.area.x, p.area.y, p.w(), table_h);
    let inner = p.panel_box(
        table_rect,
        &PanelSpec {
            title: "Colab jobs",
            right_title: Some(&right_title),
            badge_left: Some(&badge_left),
            focused: true,
            alert,
            emergency: state.is_emergency_active(),
            ..PanelSpec::default()
        },
    );
    p.with_area(inner, |p| render_table(p, state));

    if show_telemetry {
        let tele_rect = Rect::new(p.area.x, p.area.y + table_h, p.w(), p.h() - table_h);
        render_rate_telemetry(p, state, tele_rect);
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
