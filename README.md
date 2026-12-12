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
| `crates/ultra-tui` | Edward Tufte `ratatui` TUI (operational state first, allowances second, evidence third; `Dark`/`Light`/`Mono` + `NO_COLOR`; grapheme-width truncation & ANSI/BiDi sanitization; target-frozen `K` kill-switch FSM; 99 deterministic `TestBackend` visual fixtures). |
| `crates/ultra-cli` | Fast `<2 ms` `ultra` binary (`clap`), IPC client, explicit `--offline-ro` diagnostic mode, `ultra demo`, and `ultra tui`. |

## Quick Commands

```bash
# Build & verify everything (Rust + 99 TUI visual tests + 9,216 taint parity + Pyright strict)
cargo clippy --workspace --lib --bins -- -D warnings
cargo test --workspace
(cd py && pyright && python3 parity/test_taint_parity.py)

# Run offline acceptance proof (rejected unsafe leases + macOS sleep-gap shutdown recovery)
./target/release/ultra demo

# Run read-only host audit & budget conservation check
./target/release/ultra doctor
./target/release/ultra budget

# Launch Edward Tufte Ratatui TUI (demo fixture or live daemon)
./target/release/ultra tui --demo 07_shutdown_awaiting_provider
```
