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
| `crates/ultra-tui` | Edward Tufte `ratatui` TUI (operational state first, allowances second, evidence third; `Dark`/`Light`/`Mono` + `NO_COLOR`; grapheme-width truncation & ANSI/BiDi sanitization; target-frozen `K` kill-switch FSM; 264 `TestBackend` combinations). |
| `crates/ultra-cli` | `ultra` binary (`clap`), IPC client, explicit `--offline-ro` diagnostic mode, `ultra demo`, and `ultra tui`. |

## Terminal controls

The first line gives the status of a new Colab job, a stop request or the local service.
The next lines identify the action and the cause. Press `i` for details. Press `Esc` to close them.

| Demo | Main view | Details |
|---|---|---|
| `03` | An old rate measurement blocks new GPU and TPU jobs. | Colab balance, minimum reserve and the difference before other deductions. |
| `07` | The job can still cause charges until Colab confirms release. | Device assignment (lease ID), job hold and separate minimum reserve. |
| `09` | The service is offline. The current job status is unknown. | Balance and checks from the last record. |

The demo uses local test data. It sends no commands to the daemon.
If the first live read fails, the TUI retries the connection. Press `r` to retry immediately.
The TUI cannot send a stop request while offline. With `--offline-ro`, `r` reads the local ledger only.

| Key | Function |
|---|---|
| `0`, `Esc` | Open the overview or go back to the previous selection. |
| `1` to `4` | Open Budget, Checks, Bench or Doctor. |
| `/`, `j`, `k` | Find a title in the snapshot or move the selection. |
| `p` | Compare GPU rates with the current TPU. This check cannot start a lease. |
| `w` | Read the audit history and the last available interruption record. |
| `r`, `i`, `d` | Refresh data, show diagnostics or run local checks. |
| `K` | Review the lease IDs for the selected jobs. Use `Esc` to cancel. |
| `q` | Close the terminal display. |

Use the matching daemon for live controls. Earlier versions cannot process `StopTargets`.
See the [test report](GALLERY.md) and [scorecard](DESIGN_RUBRIC.md).

## Quick Commands

```bash
# Build & verify everything (Rust + 264 TUI display combinations + 9,216 taint parity + Pyright strict)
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

# Export the gallery with the three detail views. Run the terminal tests.
./target/release/ultra tui --export-html target/gallery.html
python3 fixtures/tui/terminal.py --bench
```
