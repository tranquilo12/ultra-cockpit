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

## Run with local data

The dashboard reads the local SQLite ledger and Mac checks. It does not retrieve usage from Google.
A new ledger has no Colab balance on record. The plan amount of 1,000 CU is an initial value.
A zero in the local ledger cannot confirm the balance of an account.
The Cloud total includes charges and amounts on hold.

Open two terminal tabs in the project directory. Build both programs in the first tab.

```bash
cargo build --locked --release --bin ultra --bin ultra-daemon
```

Start the local service in the first tab. Keep this tab open.

```bash
ULTRA_BIND_HTTP=0 ./target/release/ultra-daemon
```

This command uses a private Unix socket. It keeps the HTTP ports closed.
The service creates `~/.local/share/ultra-cockpit/cockpit.db` on first use.

Start the dashboard in the second tab.

```bash
./target/release/ultra tui
```

The TUI requests a local record each second. The UTC time on wide screens identifies the record.
Press `4` for the Mac check results. Press `d` to repeat the checks.
Press `q` to close the dashboard. Press `Ctrl+C` in the first tab to stop the service.
For one report, use `./target/release/ultra status` while the service runs.

## Terminal controls

Home shows Colab jobs, the budget, checks and recent activity.
A new ledger shows Mac checks in the space for activity.
Wide terminals show two columns. Narrow terminals show one column with the most important data.
Each tab uses the same space, up to 144 columns and 44 rows.
The footer stays in the same position when you change tabs.
Press `Tab` to change pages. Press `Shift-Tab` to go back one page.
The left and right arrow keys also change pages.

On Home, press `j` or `k` to select a panel. The up and down arrows also select panels.
Press `Enter` to open the selected panel. Press `z` to zoom the selected panel full screen, and press `z` or `Esc` to restore the grid.
Press `Esc` to return to the same panel. Press `Esc` again to clear the selection. The key in brackets opens a panel directly.
For example, `1` opens Usage. The Home panel shows Mac checks when the new ledger has no job history.

Press `g` to cycle meter and graph styles between `Arc` (Braille arcs with thin `━`/`─` tracks), `Blocks` (eighth-block bars), and `Dots` (Braille-dot meters).
Press `T` to change the color theme. The themes are `Tokyo Night`, `Catppuccin`, `Rose Pine`, `Dayfox`, and `Mono`.
To select a theme at start, use `--theme`, for example `--theme dayfox`.
The values `dark` and `light` select `Tokyo Night` and `Dayfox`. If `NO_COLOR` is set, the TUI uses `Mono`.
Standard and tall viewports (`>= 26` rows) insert 1-row breathing gaps between sections and above the footer, 2-cell horizontal gutters at `>= 96` columns, and 1-cell inner horizontal padding inside panels `>= 44` columns wide; compact viewports omit extra gaps so critical data stays visible.

If the terminal reports more columns than you can see, set a width limit.
For example, run `./target/release/ultra tui --demo 04 --width 88`.
The limit includes both margins. The view also fits smaller windows.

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

Run `./target/release/ultra tui --demo` to see two sample jobs.
Press `J` to compare the jobs. Wide windows show the project in a separate column.
In smaller windows, the project appears below its job.
The Total row shows the combined maximum rate and the compute units set aside for both jobs.
The hourly limit applies to the rate only.
Press `j` to select the second job. Press `i` for its ID and time limits.

Press `]` to see a stop request. Press `]` again to see the balance check after release.
Press `[` to return to the previous example.
Run `./target/release/ultra tui --demo 07` to start at the stop request.
Press `2` to see the old usage measurement. Press `a` to see all checks.
Press `i` to see the selected record and its audit number. Press `Esc` to return.
Demo mode uses local test data. It sends no commands to the daemon.

| Key | Function |
|---|---|
| `?` | Show the keyboard controls. |
| `j`, `k` | Select the next or previous panel, job, project or check. |
| `Enter` | Open the selected Home panel. On Jobs, Usage or System, show or hide details. |
| `z` | Toggle full-screen zoom on the focused Home panel (`Esc` restores the grid). |
| `g` | Cycle meter and graph style (`Arc` / `Blocks` / `Dots`). |
| `T` | Cycle color theme (`Tokyo Night`, `Catppuccin`, `Rose Pine`, `Dayfox`, `Mono`; or pass `--theme`). |
| `i`, `Esc` | Show details or return to the previous view. |
| `a` | Switch between issues and all checks on System. |
| `3`, `4` | Open benchmarks or local diagnostics. |
| `/`, `5` | Search titles or open the last search. |
| `p` | Compare GPU rates with the current TPU. This preview cannot start a job. |
| `w` | Read the audit history and the last available interruption record. |
| `r`, `d` | Refresh data or run local checks. |
| `K` | Review all jobs that can still cause charges. Press `Enter` to confirm the stop. Press `Esc` to cancel. |
| `q` | Close the terminal display. |

If the first read fails, the TUI shows Mac checks and the service command. It retries the connection. Press `r` to retry immediately.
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

# Export the terminal views and 10-frame review sheet. Run the terminal tests.
./target/release/ultra tui --export-html target/gallery.html
./target/release/ultra tui --export-review-html target/review.html --theme tokyo-night
python3 fixtures/tui/terminal.py --bench
```
