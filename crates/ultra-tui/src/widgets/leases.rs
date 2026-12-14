//! Jobs show maximum rates and amounts set aside, never estimated spend.
use super::{
    Panel, PanelSpec, VizStyle, balance_is_current, clock, cu, elapsed, orbit_viz, pct_label,
    raw_ratio,
};
use crate::AppState;
use ratatui::layout::Rect;
use ultra_contract::{AdmissionBannerState, LeaseView};
use ultra_domain::{Accelerator, LaneKind, LeaseState, MilliCu};
use unicode_width::UnicodeWidthStr;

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
        let status = if width < 60 {
            rate_end - 24
        } else if tight {
            rate_end - 25
        } else {
            rate_end - 26
        };
        let device = if width >= 74 {
            Some(status - 14)
        } else if width >= 72 {
            Some(status - 13)
        } else {
            None
        };
        let project = (width >= 98).then(|| status - 36);
        let gap_before_next = if width >= 74 || (device.is_none() && width >= 62) {
            4
        } else {
            3
        };
        let job_width = project
            .or(device)
            .unwrap_or(status)
            .saturating_sub(gap_before_next);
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
        p.text(
            y,
            self.status,
            15,
            status(job),
            status_style(p, job, selected),
        );
        p.right(y, self.rate_end, 9, maximum_rate(job).format_cu(), ink);
        p.right(y, p.w(), 12, job.reserved_mcu.format_cu(), ink);
        if selected {
            p.highlight(y, 1 + u16::from(self.project.is_none()));
        }
    }

    fn summary(
        &self,
        p: &mut Panel<'_>,
        mut y: u16,
        state: &AppState,
        end: u16,
        show_telemetry: bool,
    ) -> u16 {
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
        p.text(y, 2, 12, "Hourly limit", t.secondary());
        if !show_telemetry {
            let delta = limit.0.saturating_sub(rate);
            let ratio = raw_ratio(rate, limit.0).unwrap_or(0.0);
            let margin = rate_margin(delta);
            let ink = if delta < 0 {
                t.danger()
            } else if ratio >= 0.95 {
                t.hold()
            } else {
                t.secondary()
            };
            let bar_style = p.usage_style(ratio);
            let margin_end = if p.w() < 60 {
                self.rate_end - 8
            } else {
                self.rate_end - 10
            };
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
        }
        p.right(y, self.rate_end, 9, limit.format_cu(), t.secondary());
        y + 1
    }
}

fn render_selected_inspector(
    p: &mut Panel<'_>,
    state: &AppState,
    job: &LeaseView,
    mut y: u16,
) -> u16 {
    let t = p.theme;
    let s = &state.snapshot;
    let sep = t.glyphs.sep_dot;

    p.rule(y);
    y += 1;
    if y >= p.h() {
        return y;
    }

    let heading_right = job.job_label.as_str();
    p.text(y, 2, 16, "Selected job", t.heading());
    p.right(
        y,
        p.w(),
        p.w().saturating_sub(20),
        heading_right,
        t.heading(),
    );
    y += 1;

    let release_posture = match job.state {
        LeaseState::Active => "Active lease".to_owned(),
        LeaseState::StopRequested => stop_age(state, job).map_or_else(
            || "Waiting for Colab confirmation".to_owned(),
            |age| format!("Stop requested {age}; awaiting Colab"),
        ),
        LeaseState::Unknown => "Status unknown; check Colab".to_owned(),
        _ if job.release_confirmed_wall_s.is_none() => {
            "No release confirmation on record".to_owned()
        }
        _ => "Released by Colab".to_owned(),
    };
    let started_age = elapsed(s.captured_wall_s.saturating_sub(job.created_wall_s).max(0) as u64);
    let (adm_state, _) = state.admission();
    let (admission_posture, adm_style) = match adm_state {
        AdmissionBannerState::Allow => (
            if s.active_leases.len() >= 2 {
                "Both lanes occupied".to_owned()
            } else {
                "Allow".to_owned()
            },
            if t.is_mono() { t.body() } else { t.good() },
        ),
        AdmissionBannerState::Hold => (format!("Hold {sep} new jobs paused"), t.hold()),
        AdmissionBannerState::Blocked => (format!("Blocked {sep} new jobs must wait"), t.danger()),
    };
    let left_col: [(&str, String, ratatui::style::Style); 3] = [
        ("Lease ID", job.lease_id.clone(), t.heading()),
        ("Release", release_posture, t.secondary()),
        ("Admission", admission_posture, adm_style),
    ];
    let right_col: [(&str, String, ratatui::style::Style); 3] = [
        ("Time limit", elapsed(job.ttl_s.0), t.body()),
        ("Safety margin", elapsed(job.tail_s.0), t.secondary()),
        (
            "Started",
            format!("{} UTC ({started_age} ago)", clock(job.created_wall_s)),
            t.secondary(),
        ),
    ];

    if p.w() >= 76 {
        let mid = p.w() / 2;
        for row_idx in 0..3 {
            if y >= p.h() {
                break;
            }
            let (lk, lv, ls) = &left_col[row_idx];
            let (rk, rv, rs) = &right_col[row_idx];
            p.text(y, 2, 10, lk, t.secondary());
            p.text(y, 13, mid.saturating_sub(15), lv, *ls);
            p.text(y, mid + 1, 14, rk, t.secondary());
            p.right(y, p.w(), p.w().saturating_sub(mid + 16), rv, *rs);
            y += 1;
        }
    } else {
        for (k, v, st) in left_col.iter().chain(right_col.iter()) {
            if y >= p.h() {
                break;
            }
            p.text(y, 2, 14, k, t.secondary());
            p.right(y, p.w(), p.w().saturating_sub(17), v, *st);
            y += 1;
        }
    }
    y
}

fn render_inline_gpu_comparison(p: &mut Panel<'_>, state: &AppState, mut y: u16) -> u16 {
    let s = &state.snapshot;
    let t = p.theme;
    if state.offline() || state.missing_release() || s.reconciliation_pending || y + 5 > p.h() {
        return y;
    }
    let tpu = s
        .active_leases
        .iter()
        .find(|l| l.lane == LaneKind::Tpu && l.state.potentially_burning());
    let base = tpu.map_or(0, |l| l.rate_max_mcu_h.0);
    let limit = s.max_combined_rate_mcu_h.0;
    let max = Accelerator::A100_80G
        .surged_rate_mcu_h()
        .0
        .saturating_add(base)
        .max(limit)
        .max(1);
    let limit_ratio = (limit.max(0) as f64 / max as f64).clamp(0.0, 1.0);

    p.rule(y);
    y += 1;
    let header_left = format!(
        "GPU rate comparison ({})",
        tpu.map_or("no active TPU", |l| l.accelerator.short_name())
    );
    p.text(y, 2, p.w().saturating_sub(24), &header_left, t.heading());
    p.right(
        y,
        p.w(),
        22,
        format!("Ceiling {} CU/h", cu(MilliCu(limit))),
        t.secondary(),
    );
    y += 1;

    let sep = t.glyphs.sep_dot;
    let rows: Vec<_> = [
        Accelerator::G4Blackwell,
        Accelerator::A100_80G,
        Accelerator::L4Ada,
    ]
    .into_iter()
    .map(|gpu| {
        let total = base.saturating_add(gpu.surged_rate_mcu_h().0);
        let margin = limit.saturating_sub(total);
        let raw = raw_ratio(total, limit).unwrap_or(0.0);
        let active = s
            .active_leases
            .iter()
            .any(|l| l.accelerator == gpu && l.state.potentially_burning());
        let verdict = if margin < 0 {
            "Over limit"
        } else {
            "Fits rate"
        };
        let summary = format!(
            "{} CU/h {sep} {} {} {sep} {verdict}{}",
            cu(MilliCu(total)),
            cu(MilliCu(margin.saturating_abs())),
            if margin < 0 { "over" } else { "free" },
            if active { " (Current)" } else { "" },
        );
        (gpu, total, margin, raw, active, summary)
    })
    .collect();

    // Share ONE bar width across all 3 rows so every `│` ceiling tick lands in the same column.
    let max_sum_w = rows
        .iter()
        .map(|(_, _, _, _, _, s)| s.width())
        .max()
        .unwrap_or(0)
        .min(48) as u16;
    let bar_x = 13u16;
    let bar_w = p.w().saturating_sub(bar_x + max_sum_w + 2);

    for (gpu, total, margin, raw, active, summary) in rows {
        if y >= p.h() {
            break;
        }
        let name_style = if active { t.heading() } else { t.body() };
        p.text(y, 2, 10, gpu.short_name(), name_style);

        let row_style = if margin < 0 {
            t.danger()
        } else if raw >= 0.85 {
            t.hold()
        } else if !t.is_mono() {
            t.good()
        } else {
            t.body()
        };
        if bar_w >= 8 {
            p.track_meter(
                y,
                bar_x,
                bar_w,
                total,
                max,
                Some(limit_ratio),
                row_style,
                state.viz_style,
            );
        }
        p.right(y, p.w(), max_sum_w, &summary, row_style);
        y += 1;
    }
    y
}

fn render_table(p: &mut Panel<'_>, state: &AppState, show_telemetry: bool) {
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
    y = columns.summary(
        p,
        y,
        state,
        p.h().saturating_sub(reserved_rows),
        show_telemetry,
    );

    // Tall framed Jobs workspace: integrate the selected job inspector + GPU comparison
    // directly inside the lower half so there is never an empty void.
    if show_telemetry
        && p.h() >= y + 7
        && let Some(job) = selected
    {
        y += 1;
        y = render_selected_inspector(p, state, job, y);
        if y + 6 <= p.h() {
            y += 1;
            y = render_inline_gpu_comparison(p, state, y);
        }
        if y < p.h() {
            let note_y = (y + u16::from(y + 1 < p.h())).min(p.h().saturating_sub(1));
            p.text(
                note_y,
                2,
                p.w() - 2,
                "CU means compute units. The amount set aside can exceed actual use.",
                t.secondary(),
            );
        }
        return;
    }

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
    let sep = t.glyphs.sep_dot;
    let rate = s.combined_rate_mcu_h.0;
    let limit = s.max_combined_rate_mcu_h.0;
    let raw = raw_ratio(rate, limit);
    let ratio = raw.unwrap_or(0.0);
    let held: i64 = s.active_leases.iter().map(|j| j.reserved_mcu.0).sum();
    let right = format!(
        "{} / {} CU/h",
        cu(s.combined_rate_mcu_h),
        cu(s.max_combined_rate_mcu_h)
    );
    let title = format!("Colab jobs {sep} Rate ceiling");
    let inner = p.panel_box(
        rect,
        &PanelSpec {
            title: &title,
            right_title: Some(&right),
            alert: if limit > 0 && rate > limit {
                Some(AdmissionBannerState::Blocked)
            } else {
                None
            },
            emergency: state.is_emergency_active(),
            ..PanelSpec::default()
        },
    );
    p.with_area(inner, |p| {
        let delta = limit.saturating_sub(rate);
        let margin = rate_margin(delta);
        let margin_style = if delta < 0 {
            t.danger()
        } else if ratio >= 0.95 {
            t.hold()
        } else {
            t.secondary()
        };
        let bar_style = p.usage_style(ratio);

        if state.viz_style == VizStyle::ArcBraille
            && !t.glyphs.ascii_only
            && p.h() >= 4
            && p.w() >= 48
        {
            let pct = pct_label(raw);
            let accent = raw.filter(|r| *r > 1.0).map(|_| t.palette.red);
            orbit_viz::render_arc_gauge(
                p.buf,
                Rect::new(p.area.x, p.area.y, 18, 4),
                "Rate",
                ratio.clamp(0.0, 1.0),
                &pct,
                accent,
                t,
            );
            let rx = 20u16;
            let rw = p.w().saturating_sub(rx);
            let label = if rw >= 48 {
                "Combined lane ceiling"
            } else {
                "Ceiling"
            };
            p.text(0, rx, 2, t.glyphs.sel_mark, p.focus);
            p.text(0, rx + 2, label.len() as u16, label, t.heading());
            p.right(
                0,
                p.w(),
                rw.saturating_sub(label.len() as u16 + 3),
                &margin,
                margin_style,
            );
            p.track_meter(1, rx, rw, rate, limit, None, bar_style, state.viz_style);
            let line2 = if balance_is_current(state) && rw >= 44 {
                format!(
                    "Set aside: {} CU {sep} Colab: {} CU left",
                    cu(MilliCu(held)),
                    cu(s.allowances.colab_available_mcu)
                )
            } else if s.allowances.colab_balance_recorded && !balance_is_current(state) && rw >= 48
            {
                format!(
                    "Set aside: {} CU {sep} Colab: Prior balance (stale)",
                    cu(MilliCu(held))
                )
            } else {
                format!("Set aside: {} CU", cu(MilliCu(held)))
            };
            p.text(2, rx, rw, &line2, t.secondary());
            if p.h() >= 4 {
                let lanes_note = format!(
                    "Active lanes: {} of 2 (GPU + TPU ceiling)",
                    s.active_leases.len()
                );
                p.text(3, rx, rw, &lanes_note, t.secondary());
            }
        } else {
            p.track_meter(0, 0, p.w(), rate, limit, None, bar_style, state.viz_style);
            if p.h() >= 2 {
                p.text(1, 0, 2, t.glyphs.sel_mark, p.focus);
                p.text(1, 2, p.w().saturating_sub(26), &margin, margin_style);
                p.right(
                    1,
                    p.w(),
                    22,
                    format!("Set aside: {} CU", cu(MilliCu(held))),
                    t.secondary(),
                );
            }
            if p.h() >= 3 {
                p.text(
                    2,
                    0,
                    p.w(),
                    format!("Active lanes: {} of 2", s.active_leases.len()),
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
        render_table(p, state, false);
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
    let show_telemetry = p.h() >= 18;
    let job_count = if s.active_leases.len() == 1 {
        "1 active job".to_owned()
    } else {
        format!("{} active jobs", s.active_leases.len())
    };
    let right_title = if show_telemetry {
        job_count
    } else {
        format!(
            "{job_count} {sep} {} / {} CU/h",
            cu(s.combined_rate_mcu_h),
            cu(s.max_combined_rate_mcu_h)
        )
    };
    let badge_left = format!("[j/k] Select {sep} [i] Details");
    let bottom_gap = u16::from(p.h() >= 24);
    let usable_h = p.h().saturating_sub(bottom_gap);
    let panel_gap = u16::from(show_telemetry && p.h() >= 22);

    let tele_h = if show_telemetry { 6u16 } else { 0 };
    if show_telemetry {
        let tele_rect = Rect::new(p.area.x, p.area.y, p.w(), tele_h);
        render_rate_telemetry(p, state, tele_rect);
    }

    let rem_h = usable_h.saturating_sub(tele_h + panel_gap);
    let table_h = if show_telemetry { rem_h.min(23) } else { rem_h };
    let table_rect = Rect::new(p.area.x, p.area.y + tele_h + panel_gap, p.w(), table_h);
    let inner = p.panel_box(
        table_rect,
        &PanelSpec {
            title: "Active lanes",
            right_title: Some(&right_title),
            badge_left: Some(&badge_left),
            focused: true,
            alert,
            emergency: state.is_emergency_active(),
            ..PanelSpec::default()
        },
    );
    p.with_area(inner, |p| render_table(p, state, show_telemetry));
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
