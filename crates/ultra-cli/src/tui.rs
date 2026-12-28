//! Read-only terminal view of the same daemon snapshot as the menu bar.
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use super::{CockpitSnapshot, GateStatus, fetch_snapshot};

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Usage,
    Checks,
}

fn frame(snapshot: &CockpitSnapshot, page: Page) -> String {
    let mut lines = vec![
        format!(
            "Ultra Cockpit   /   {:?}   /   Ledger age {} s",
            snapshot.admission_state, snapshot.ledger_age_s
        ),
        "─────────────────────────────────────────────────".into(),
    ];
    // Only render typed totals. Never print account names, remote text or credentials.
    let mut row = |label: &str, value: String| lines.push(format!("{label:<26}{value:>23}"));
    match page {
        Page::Usage => {
            let allowance = &snapshot.allowances;
            row(
                "Colab available",
                if allowance.colab_balance_recorded {
                    format!("{} CU", allowance.colab_available_mcu.format_cu_short())
                } else {
                    "No reading".into()
                },
            );
            row(
                "Reserve floor",
                format!("{} CU", allowance.colab_floor_mcu.format_cu_short()),
            );
            row(
                "Combined rate",
                format!("{} CU/h", snapshot.combined_rate_mcu_h.format_cu_short()),
            );
            row(
                "Rate limit",
                format!(
                    "{} CU/h",
                    snapshot.max_combined_rate_mcu_h.format_cu_short()
                ),
            );
            row("Active leases", snapshot.active_leases.len().to_string());
        }
        Page::Checks => {
            row("Accounts", snapshot.accounts.len().to_string());
            let passed = snapshot
                .gates
                .iter()
                .filter(|g| g.status == GateStatus::Pass)
                .count();
            row(
                "Checks passed",
                format!("{} of {}", passed, snapshot.gates.len()),
            );
            row("Pending actions", snapshot.outbox_pending.len().to_string());
            row(
                "Reconciliation pending",
                snapshot.reconciliation_pending.to_string(),
            );
            row(
                "Stop alert",
                if snapshot.stop_worker_alert.is_some() {
                    "Check menu bar"
                } else {
                    "None"
                }
                .into(),
            );
        }
    }
    lines.join("\n")
}

fn example() -> Result<CockpitSnapshot, Box<dyn std::error::Error>> {
    let now = 1_797_000_000;
    let ledger = super::LedgerWriter::open_in_memory(now)?;
    let mut engine = super::CockpitEngine::new(ledger, super::AdmissionPolicy::default());
    let mut sample =
        engine.capture_snapshot(now, false, super::synthetic_doctor_report(now, true))?;
    // A demo has no verified account. Put the example balance only in the display copy.
    sample.allowances.colab_balance_recorded = true;
    sample.allowances.colab_available_mcu = super::MilliCu(48_000);
    Ok(sample)
}

pub(super) fn run(
    sock: &Path,
    db: &Path,
    once: bool,
    demo: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let sample = demo.then(example).transpose()?;
    let render = |page| -> Result<String, String> {
        if let Some(snapshot) = &sample {
            Ok(format!(
                "DEMO   /   Example account\n\n{}",
                frame(snapshot, page)
            ))
        } else {
            Ok(frame(&fetch_snapshot(sock, db, false)?, page))
        }
    };
    if once || !io::stdout().is_terminal() || !io::stdin().is_terminal() {
        println!("{}", render(Page::Usage)?);
        return Ok(());
    }
    // Keep the terminal in its normal line mode, including after an interrupt.
    let (commands, input) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if commands.send(line).is_err() {
                break;
            }
        }
    });
    let mut page = Page::Usage;
    loop {
        let body = match render(page) {
            Ok(view) => view,
            Err(_) => {
                "Ultra Cockpit   /   Daemon unavailable\nNo current data. Retrying in 2 seconds."
                    .into()
            }
        };
        print!("\x1b[2J\x1b[H{body}\n\n1 Usage     2 Checks     q Quit     + Return\n> ");
        io::stdout().flush()?;
        match input.recv_timeout(Duration::from_secs(2)) {
            Ok(command) => match command.trim() {
                "q" | "Q" => break,
                "1" => page = Page::Usage,
                "2" => page = Page::Checks,
                _ => {}
            },
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    println!();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_excludes_untrusted_text_and_distinguishes_missing_balance()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut snapshot = example()?;
        snapshot.admission_reason = "private account".into();
        snapshot.stop_worker_alert = Some("private account".into());
        let usage = frame(&snapshot, Page::Usage);
        let checks = frame(&snapshot, Page::Checks);
        assert!(usage.contains("48") && usage.contains("Active leases"));
        assert!(checks.contains("Check menu bar"));
        assert!(!usage.contains("private") && !checks.contains("private"));
        snapshot.allowances.colab_balance_recorded = false;
        assert!(frame(&snapshot, Page::Usage).contains("No reading"));
        Ok(())
    }
}
