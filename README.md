# ultra-cockpit

High-performance Rust control plane, CLI, and Edward Tufte Ratatui TUI for the **Google AI Ultra 5x Safe Engine (Revision 2.1)**.

## Architecture (8-Crate Workspace)

Strict hexagonal dependency boundaries enforcing single-writer ledger safety:

| Crate | Responsibility |
|---|---|
| `crates/ultra-domain` | Pure deterministic math: exact checked `u128` mCU ceiling, `MicroUsd`, `B-E-L-W-T` + overrun proof, 8-state lease FSM, two-axis taint lattice, 12-owner conservation, `bench_receipts.verdict`. Zero I/O/SQL/HTTP/clocks. |
| `crates/ultra-contract` | Versioned IPC protocol (`v1`), immutable `CockpitSnapshot`, `KillOutcome`, `DoctorReport`, `SearchHitView`. |
| `crates/ultra-store` | SQLite 3.54+ `STRICT` + `WAL` + checksummed numbered migrations, single-writer `LedgerWriter` (`BEGIN IMMEDIATE`, `trusted_schema=OFF`, `recursive_triggers=ON`), and short-transaction `mode=ro` `LedgerReader`. |
| `crates/ultra-engine` | Admission coordinator, 1,200 s settlement enforcement, macOS dual-clock (`CLOCK_UPTIME_RAW` vs `CLOCK_MONOTONIC_RAW` + `kern.bootsessionuuid`) sleep-gap & reboot recovery. |
| `crates/ultra-gates` | Read-only host diagnostics (`ultra doctor`) across the five macOS credential directories, `litellm-platform` loopback check, and host binaries. |
| `crates/ultra-control` | Exclusive single-writer `ultra-daemon` over private Unix-domain socket (`0700` dir, `0600` sock, peer UID verified), `tokio::sync::watch` snapshot publisher, priority shutdown queue, localhost HTTP (`127.0.0.1:4010/:4011/:4012`), 7 Draft 2020-12 MCP policy tools + per-scope single-flight ADC lock, and 60 s sleep-aware reaper. |
| `crates/ultra-tui` | Ratatui pages for jobs, usage and system checks. The TUI filters terminal control characters and verifies the job IDs before a stop command. |
| `crates/ultra-cli` | `ultra` binary (`clap`), IPC client, explicit `--offline-ro` diagnostic mode, `ultra demo`, and `ultra tui`. |

## Terminal controls

Home shows the next action. Press `Tab` to change pages. Press `Shift-Tab` to go back one page.
The left and right arrow keys also change pages.

The four pages need at least 64 columns and 12 rows.
Short windows use fewer blank lines and a shorter list of keys.
In a smaller window, the TUI shows the current size and the minimum size.
Enlarge the window to restore the controls. Press `q` to exit.

| Page | Key | Information |
|---|---|---|
| Home | `0` | The current condition and the next step. A stop request can precede the end of charges. |
| Jobs | `J` | Each job, project, device, maximum hourly rate and number of compute units (CU) set aside. |
| Usage | `1` | Colab balance, reserve, hourly rate limit, monthly use and project costs. |
| System | `2` | One problem at a time. The total shows how many of the 12 checks passed. |

Run `./target/release/ultra tui --demo 07` for the stop request example.
Press `2` to see the old usage measurement. Press `a` to see all checks.
Press `i` to see the selected record and its audit number. Press `Esc` to return.
Demo mode uses local test data. It sends no commands to the daemon.

| Key | Function |
|---|---|
| `?` | Show the keyboard controls. |
| `j`, `k` | Select the next or previous job, project or check. |
| `i`, `Esc` | Open details or return to the previous view. |
| `a` | Switch between issues and all checks on System. |
| `3`, `4` | Open benchmarks or local diagnostics. |
| `/`, `5` | Search titles or open the last search. |
| `p` | Compare GPU rates with the current TPU. This preview cannot start a job. |
| `w` | Read the audit history and the last available interruption record. |
| `r`, `d` | Refresh data or run local checks. |
| `K` | Review all jobs that can still cause charges. Press `Enter` to confirm the stop. Press `Esc` to cancel. |
| `q` | Close the terminal display. |

If the first live read fails, the TUI retries the connection. Press `r` to retry immediately.
The TUI cannot send a stop request while offline. With `--offline-ro`, `r` reads the local ledger only.

Use the matching daemon for live controls. Earlier versions cannot process `StopTargets`.
See the [test report](GALLERY.md) and [scorecard](DESIGN_RUBRIC.md).

## Quick Commands

```bash
# Build & verify everything (Rust + 396 TUI display combinations + 9,216 taint parity + Pyright strict)
cargo clippy --workspace --lib --bins -- -D warnings
cargo test --workspace
(cd py && pyright && python3 parity/test_taint_parity.py)

# Run offline acceptance proof (rejected unsafe leases + macOS sleep-gap shutdown recovery)
./target/release/ultra demo

# Run read-only host audit & budget conservation check
./target/release/ultra doctor
./target/release/ultra budget

# Build both binaries. Run the isolated demo.
cargo build --locked --release --bin ultra --bin ultra-daemon
./target/release/ultra tui --demo 07

# Export the terminal views. Run the terminal tests.
./target/release/ultra tui --export-html target/gallery.html
python3 fixtures/tui/terminal.py --bench
```
