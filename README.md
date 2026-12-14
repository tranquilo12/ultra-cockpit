# ultra-cockpit

High-performance Rust control plane, CLI, and Edward Tufte Ratatui TUI for the **Google AI Ultra 5x Safe Engine (Revision 2.1)**.

## Architecture (8-Crate Workspace)

Strict hexagonal dependency boundaries enforcing single-writer ledger safety:

| Crate | Responsibility |
|---|---|
| `crates/ultra-domain` | Pure deterministic math: exact checked `u128` mCU ceiling, `MicroUsd`, `B-E-L-W-T` + overrun proof, 8-state lease FSM, two-axis taint lattice, 12-owner conservation, `bench_receipts.verdict`. Zero I/O/SQL/HTTP/clocks. |
| `crates/ultra-contract` | Versioned IPC protocol (`v1`) with `"UC" + u32_le + postcard` binary framing, `Arc<CockpitSnapshot>`, `KillOutcome`, `DoctorReport`, `SearchHitView`, and 4 KiB zero-syscall `mmap` seqlock shared header (`status.shm`). |
| `crates/ultra-store` | SQLite 3.54+ `STRICT` + `WAL` + checksummed migrations (v3 covering indexes, `prepare_cached`, 64 MiB mmap), single-writer `LedgerWriter` (`BEGIN IMMEDIATE`, `trusted_schema=OFF`, `recursive_triggers=ON`), short-transaction `mode=ro` `LedgerReader`, and read-only `rag.db` FTS search (`search_rag_db`). |
| `crates/ultra-engine` | Admission coordinator, 1,200 s settlement enforcement, zero-fork macOS dual-clock (`mach_absolute_time` + `mach_continuous_time` + cached `kern.bootsessionuuid` + 50 ms wall anchor, `19.5 ns` p50) sleep-gap & reboot recovery. |
| `crates/ultra-gates` | Read-only host diagnostics (`ultra doctor`) across five macOS credential dirs, `litellm-platform` loopback check, stat-inode L1/L2 cached host binaries (`<sdk_root>/VERSION` for `gcloud`), fail-safe non-blocking idle port pre-check, native macOS `libproc` listener inspection, and G9/G10/G12 probes. |
| `crates/ultra-control` | Pinned `"ultra-ledger-writer"` OS thread with priority shutdown preemption, lock-free `ArcSwap<SnapshotBundle>` read plane, dual-mode binary push UDS IPC (`0700` dir, `0600` sock, peer UID verified), `Notify`-driven outbox + 1,200 s settlement watcher, HTTP/2 Google Cloud REST collectors + single-flight ADC, localhost HTTP/SSE (`127.0.0.1:4010/:4011/:4012`), and `ultra-bench` harness. |
| `crates/ultra-tui` | Ratatui pages for jobs, usage and system checks. The TUI filters terminal control characters and verifies the job IDs before a stop command. |
| `crates/ultra-cli` | Lean `ultra` binary (`clap`, zero HTTP/TLS dependencies), binary `postcard` IPC, `status --fast` `mmap` seqlock reader, `SyncTelemetryWait`, persistent UDS `Subscribe` push TUI, `--offline-ro` diagnostics, and `ultra demo`. |

## Frontier Backend Performance

All 13 frontier backend targets are met end-to-end across Waves 1–3b on macOS (see [FRONTIER_BACKEND_BENCHMARKS.md](FRONTIER_BACKEND_BENCHMARKS.md) for full methodology, per-wave data, and raw JSON ledgers):

- **Dual-clock sample (`M1`):** `1.08 ms` → **`19.5 ns`** (**55,209×** speedup; zero subprocess forks or heap allocations).
- **In-proc / Actor snapshot read (`M2` / `M2b`):** `1,709 ns` / `1,224.5 us` → **`7.16 ns`** (**239×**) / **`0.083 us`** (**14,753×**) via `ArcSwap` + `Arc<CockpitSnapshot>`.
- **UDS IPC / `mmap` seqlock (`M3` / `M4`):** `1,242.3 us` JSON → **`11.5 us`** persistent binary `postcard` (**108×**), **`43.7 us`** push wake, and **`3.91 ns`** via 4 KiB `status.shm`.
- **Aged 10k-row SQLite snapshot (`M5`):** `397.5 us` → **`149.3 us`** (**2.66×**) with schema v3 covering indexes and `prepare_cached`.
- **Host diagnostics & probes (`M6` / `M7`):** `441.3 / 449.6 ms` → **`0.746 ms`** cold / **`0.013 ms`** warm (**592× / 34,256×**); keep-alive loopback probes `5.03 ms` → **`0.104 ms`** (**48.6×**).
- **Stop outbox & settlement recovery (`M8` / `M9`):** `9,944 ms` → **`1.43 ms`** (**6,955×**); 1,200 s post-cooldown auto-unlock recovered at **`3.51 ms`** lag.
- **Live Cloud REST sync (`M10`):** BigQuery `10.68 s` CLI → **`713.3 ms`** live HTTP/2 `JOB_CREATION_OPTIONAL` (**15.0×**) / **`0.013 ms`** warm 60 s coherence cache; full warm sync `14.36 s` → **`3.97 ms`** (**3,619×**).

## Run with local data

To run with strictly local SQLite ledger and Mac checks (no Google Cloud or CLI collectors), set `ULTRA_DISABLE_COLLECTORS=1`.
A new ledger has no Colab balance on record. The plan amount of 1,000 CU is an initial value.
A zero in the local ledger cannot confirm the balance of an account.
The Cloud total includes charges and amounts on hold.

Open two terminal tabs in the project directory. Build both programs in the first tab.

```bash
cargo build --locked --release --bin ultra --bin ultra-daemon
```

Start the local service in the first tab. Keep this tab open.

```bash
ULTRA_BIND_HTTP=0 ULTRA_DISABLE_COLLECTORS=1 ./target/release/ultra-daemon
```

This command binds the private Unix socket (`daemon.sock`) and 4 KiB seqlock shared header (`status.shm`) while keeping HTTP ports closed. (Omit `ULTRA_DISABLE_COLLECTORS=1` to enable live read-only `agy`, BigQuery REST, Colab, and localhost probes.)
The service creates `~/.local/share/ultra-cockpit/cockpit.db` on first use.

Start the dashboard in the second tab.

```bash
./target/release/ultra tui
```

The TUI maintains a single persistent binary `Subscribe` push stream over the Unix socket (`0` idle polls/sec). The UTC time on wide screens identifies the record.
Press `4` for the Mac check results. Press `d` to repeat the checks.
Press `q` to close the dashboard. Press `Ctrl+C` in the first tab to stop the service.
While the daemon runs, `./target/release/ultra status --fast` reads `status.shm` directly in nanoseconds, `./target/release/ultra sync` triggers a parallel collector refresh via `SyncTelemetryWait`, and `./target/release/ultra probe` runs G9/G10/G12 probes.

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

# Fast daemon status (~4 ns mmap shm), live sync & G9/G10/G12 probes (requires running ultra-daemon)
./target/release/ultra status --fast
./target/release/ultra sync
./target/release/ultra probe

# Run standardized backend benchmark suite (isolated temp DB/UDS/SHM; add --live-cloud for live GCP/agy)
cargo build --locked --release --bin ultra-bench
./target/release/ultra-bench --wave verify --out target/bench/verify.json

# Build both binaries. Run the isolated demo.
cargo build --locked --release --bin ultra --bin ultra-daemon
./target/release/ultra tui --demo 07

# Export the terminal views and 10-frame review sheet. Run the terminal tests.
./target/release/ultra tui --export-html target/gallery.html
./target/release/ultra tui --export-review-html target/review.html --theme tokyo-night
python3 fixtures/tui/terminal.py --bench
```
