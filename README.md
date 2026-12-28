# Ultra Cockpit

Check Colab balances, runtime costs and project budgets from the Mac menu bar.
Use Control Centre to review a request before you start a runtime.
The terminal view reads the same local data.

<p>
  <img src="docs/ultra-summary.png" width="340" alt="The Summary panel shows the account balance, quota and cloud costs.">
  <img src="docs/ultra-cockpit.gif" width="340" alt="The four Usage tabs show the summary, available hardware, project budgets and balance history.">
</p>

The native panel tests use example accounts. The figures in these images are test data.

## Install on macOS

Use macOS 26 or later, Xcode with Swift 6.2, and the Rust toolchain for this workspace.
The installer needs write access to `/Applications` and an Apple Development certificate for team `G79P94VFF2`.
Use the staging command below for a local test without that certificate.

Run this command from the repository root.

```bash
./apps/UltraCockpit/build_app.sh
```

The installer builds and signs the daemon, command-line tool and Liquid Glass app.
It stops the two LaunchAgents and backs up the ledger before it changes the active release.
Keep the backup path and rollback command from the installer output.

| Location or service | Function |
|---|---|
| `/Applications/UltraCockpit.app` | Open the panel from Finder or Spotlight. |
| `~/.local/share/ultra-cockpit/current` | This link selects the release for the daemon and CLI. |
| `~/.local/bin/ultra` | The installer creates this link if the path is free. |
| `local.ultra-cockpit.daemon` | The daemon owns the ledger and serves the local socket. |
| `local.ultra-cockpit.menubar` | This agent starts the app at login with the panel closed. |

Add `~/.local/bin` to your shell path. Check the installation.

```bash
export PATH="$HOME/.local/bin:$PATH"
ultra status --fast
open /Applications/UltraCockpit.app
```

If the status check fails, examine `~/.local/share/ultra-cockpit/daemon.stderr.log`.
Use `ultra status --offline-ro` to read the ledger without the daemon.
A local status check does not confirm access to a cloud account.

## Menu bar and Control Centre

The menu bar application uses IPC version 4 for control requests. Update the application and daemon together.

- Select the menu bar icon to open the panel.
- Select **Control Centre** or press **⌘O** to expand the menu bar panel.
- Select **Collapse** or press **Escape** to return to the compact panel. An open sheet receives Escape first.
- Select **Pin** to keep the panel on the desktop. Both sizes keep the same account selection.
- Use **Usage** for quota and balances, **Services** for local services and costs, and **Checks** for diagnostics.

For one account, **Usage** shows the Colab balance, hourly rate and assignment count above four tabs.
**Summary** shows the plan and quota. **Runtimes** lists the hardware options. Eligibility does not guarantee capacity.
**Budgets** shows reserved and available compute units for each project across accounts. **History** shows the selected account at each observation time.
A change of account returns the panel to **Summary**.

The panel uses Newsreader and Instrument Sans from the website. The app loads both fonts for this process only.
The macOS **Reduce Motion** setting disables panel growth and movement between tabs.

The account selector controls the displayed data and the launch target. It does not change the active command-line interface (CLI) account.
With multiple profiles and **All** selected, choose one target before launch.
The panel opens the most urgent task first. New data does not change the open tab.

| Tab | Shortcut | Task |
|---|---|---|
| Runtimes & Stop | ⌘1 | Check stop progress or stop one runtime. **Stop All** includes all profiles and GCE builds. |
| Launch & Calibration | ⌘2 | Check the profile, cost and sleep policy. Approve the request before launch. |
| Budgets & Settlements | ⌘3 | Compare project limits with charges. Check settlements for the selected account. |
| Accounts & Gates | ⌘4 | Check the active CLI account, duplicate identities and failed checks. |

After an app restart, **Form values** identifies entries from the current form. The daemon checks the approval before launch.

The adapter requires the Python environment of `google-colab-cli` 0.8.1. The daemon reads an existing OAuth credential from the macOS Keychain.
It does not initiate sign-in or save tokens. Set `ULTRA_COLAB_AUTH=adc` only for user ADC credentials. The daemon never changes the selected credential source.
The account view shows the verified Google ID when available. The CLI supplies consumption through its internal service.
The public Colab API supplies [runtime inventory](https://developers.google.com/colab/api/reference/rest/v1beta/runtimes/list), [hardware eligibility](https://developers.google.com/colab/api/reference/rest/v1beta/runtimespecs/list), and [subscription](https://developers.google.com/colab/api/reference/rest/v1beta/TopLevel/getSubscription).
An inventory error does not invalidate a separate consumption reading. Eligibility does not guarantee capacity.

For a local test build, use `./apps/UltraCockpit/build_app.sh --no-install --adhoc-sign`.
This command stages the application and both Rust binaries in `apps/UltraCockpit/.build/staging`.
It does not start the daemon, install a LaunchAgent, or replace the installed application.

## Terminal view

Run `ultra tui` for a read-only view of the daemon. The display updates every two seconds.
Enter `1` for Usage, `2` for Checks or `q` to quit. Press Return after each choice.

```bash
ultra tui --once
ultra tui --demo
```

The first command prints one live snapshot. The second command uses an in-memory example.
It does not contact the daemon or a cloud service.

[![Terminal example of Usage and Checks](docs/ultra-tui.gif)](docs/ultra-tui.png)

## Command line

```bash
ultra doctor
ultra budget
ultra gates
ultra demo
```

Use `ultra sync` to update telemetry. Use `ultra probe` to run the service checks.

## Architecture

Only the daemon writes to the live ledger.

| Component | Responsibility |
|---|---|
| `crates/ultra-domain` | Pure deterministic math: exact checked `u128` mCU ceiling, `MicroUsd`, `B-E-L-W-T` + overrun proof, 8-state lease FSM, two-axis taint lattice, 12-owner conservation, `bench_receipts.verdict`. Zero I/O/SQL/HTTP/clocks. |
| `crates/ultra-contract` | Versioned IPC protocol (v3 snapshots and v4 control requests) with `"UC" + u32_le + postcard` binary framing & JSON lines, `Arc<CockpitSnapshot>`, `KillOutcome`, `DoctorReport`, `SearchHitView`, and 4 KiB zero-syscall `mmap` seqlock shared header (`status.shm`). |
| `crates/ultra-store` | SQLite 3.54+ `STRICT` + `WAL` + checksummed migrations (v4 Colab history, v3 covering indexes, `prepare_cached`, 64 MiB mmap), single-writer `LedgerWriter` (`BEGIN IMMEDIATE`, `trusted_schema=OFF`, `recursive_triggers=ON`), short-transaction `mode=ro` `LedgerReader`, and read-only `rag.db` FTS search (`search_rag_db`). |
| `crates/ultra-engine` | Admission coordinator, 1,200 s settlement enforcement, zero-fork macOS dual-clock (`mach_absolute_time` + `mach_continuous_time` + cached `kern.bootsessionuuid` + 50 ms wall anchor, `19.5 ns` p50) sleep-gap & reboot recovery. |
| `crates/ultra-gates` | Read-only host diagnostics (`ultra doctor`) across five macOS credential dirs, `litellm-platform` loopback check, stat-inode L1/L2 cached host binaries (`<sdk_root>/VERSION` for `gcloud`), fail-safe non-blocking idle port pre-check, native macOS `libproc` listener inspection, and G9/G10/G12 probes. |
| `crates/ultra-control` | Pinned `"ultra-ledger-writer"` OS thread with priority shutdown preemption, lock-free `ArcSwap<SnapshotBundle>` read plane, dual-mode binary/JSON push UDS IPC (`0700` dir, `0600` sock, peer UID verified), read-only Colab monitor and offline outbox simulation, HTTP/2 Google Cloud REST collectors + single-flight ADC, localhost HTTP/SSE (`127.0.0.1:4010/:4011/:4012`), and `ultra-bench` harness. |
| `crates/ultra-cli` | Lean `ultra` binary (`clap`, zero HTTP/TLS dependencies), binary `postcard` IPC, `status --fast` `mmap` seqlock reader, `SyncTelemetryWait`, `--offline-ro` diagnostics, and `ultra demo`. |
| `apps/UltraCockpit` | Native macOS 27 Liquid Glass Menu Bar HUD (`UltraCockpit.app`, Swift 6 / AppKit + SwiftUI) subscribing via zero-polling `daemon.sock` JSON push + C11 atomic `status.shm` cold hydration (`CUltraShm`). |

## Historical backend results before Release 1

All 13 frontier backend targets are met end-to-end across Waves 1–3b on macOS (see [FRONTIER_BACKEND_BENCHMARKS.md](FRONTIER_BACKEND_BENCHMARKS.md) for full methodology, per-wave data, and raw JSON ledgers):

- **Dual-clock sample (`M1`):** `1.08 ms` → **`19.5 ns`** (**55,209×** speedup; zero subprocess forks or heap allocations).
- **In-proc / Actor snapshot read (`M2` / `M2b`):** `1,709 ns` / `1,224.5 us` → **`7.16 ns`** (**239×**) / **`0.083 us`** (**14,753×**) via `ArcSwap` + `Arc<CockpitSnapshot>`.
- **UDS IPC / `mmap` seqlock (`M3` / `M4`):** `1,242.3 us` JSON → **`11.5 us`** persistent binary `postcard` (**108×**), **`43.7 us`** push wake, and **`3.91 ns`** via 4 KiB `status.shm`.
- **Aged 10k-row SQLite snapshot (`M5`):** `397.5 us` → **`149.3 us`** (**2.66×**) with schema v3 covering indexes and `prepare_cached`.
- **Host diagnostics & probes (`M6` / `M7`):** `441.3 / 449.6 ms` → **`0.746 ms`** cold / **`0.013 ms`** warm (**592× / 34,256×**); keep-alive loopback probes `5.03 ms` → **`0.104 ms`** (**48.6×**).
- **Stop outbox & settlement recovery (`M8` / `M9`):** `9,944 ms` → **`1.43 ms`** (**6,955×**); 1,200 s post-cooldown auto-unlock recovered at **`3.51 ms`** lag.
- **Live Cloud REST sync (`M10`):** BigQuery `10.68 s` CLI → **`713.3 ms`** live HTTP/2 `JOB_CREATION_OPTIONAL` (**15.0×**) / **`0.013 ms`** warm 60 s coherence cache; full warm sync `14.36 s` → **`3.97 ms`** (**3,619×**).

## Verification Suite

```bash
# Rust workspace lints, unit/integration tests, and release binaries
cargo clippy --workspace --lib --bins -- -D warnings
cargo test --workspace
cargo build --locked --release --bin ultra --bin ultra-daemon

# Python strict type check & 9,216-pair SQLite taint lattice parity
(cd py && pyright && python3 parity/test_taint_parity.py)

# Test the CLI adapter with a fake network and simulated credentials.
"$HOME/.local/share/uv/tools/google-colab-cli/bin/python" -I -B crates/ultra-control/src/test_colab_observe.py

# Test Swift with an isolated daemon and a temporary ledger.
./apps/UltraCockpit/build_app.sh --no-install --adhoc-sign
ULTRA_TEST_DAEMON="$PWD/apps/UltraCockpit/.build/staging/current/ultra-daemon" swift test --package-path apps/UltraCockpit

# Draw the menu panel and the Control Centre with synthetic data in both themes.
ULTRA_RENDER_MATRIX_DIR="$PWD/apps/UltraCockpit/.build/panel-final" swift test --package-path apps/UltraCockpit --filter VisualMatrixTests

# Standardized backend benchmark suite (isolated temp DB/UDS/SHM; add --live-cloud for live GCP/agy)
cargo build --locked --release --bin ultra-bench
./target/release/ultra-bench --wave verify --out target/bench/verify.json
```
