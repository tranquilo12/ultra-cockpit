# Ultra Cockpit · Release 1 verification · 16 December 2026

Release 1 passed the offline checks in this checkout. Stop before V01, the live Google account check.

## Resume here

Read [Release 1 acceptance tests](ULTRA_COCKPIT_ASSESSMENT.md#11-proposed-releases).
The user approved implementation after the assessment. The user excluded live verification.
No roadmap wave is active.

Run this local check first from the repository root.

```sh
git status --short --untracked-files=all
```

Keep the current checkout. The commits alone do not contain the complete application.
Do not install the application, start live collectors, change credentials, or allocate a runtime.
Wait for explicit approval before V01. Separate approval is necessary for runtime control.

## Results for R1.1 through R1.7

| Check | Offline result |
|---|---|
| Rust workspace | 52 tests passed. Clippy passed with warnings as errors. |
| Swift package | 15 tests passed with the staged daemon. The tests used temporary sockets, shared memory and databases. |
| Colab adapter | 6 tests passed with the installed CLI library and a simulated network. One successful check sent five simulated GET requests. |
| Data policy | Pyright reported no errors. All 9,216 Python and SQLite pairs matched. |
| Ledger | The version 3 upgrade retained the unresolved lease and its queued operation. No test charged a reservation as actual use. |
| Restart | Two isolated daemon starts retained history and the manual entry. The daemon rejected a stop request. SQLite reported no integrity errors. |
| Menu bar | The account panel rendered in light and dark modes with synthetic data. The installed application did not run as part of this check. |
| Package | The release build, local signature check and property list check passed. The CLI demonstration and local benchmark passed with cloud checks off. |

The staged application is in `apps/UltraCockpit/.build/staging/UltraCockpit.app`.
The staged binaries and local logs are in `target/r1-offline/`.
The installed application, LaunchAgents, credentials and live ledger stayed unchanged.

## Limits and next evidence

The monitor uses the Python environment of `google-colab-cli` 0.8.1.
It uses OAuth by default. It uses user ADC only with `ULTRA_COLAB_AUTH=adc`.
The adapter requires a verified Google subject. It does not sign in or switch accounts automatically.
The CLI consumption interface is internal. Google can change it.

The account estimate assumes a constant rate and an 80 CU floor.
Grant expiry, session charges and the time of final settlement remain unknown.
A zero assignment count cannot confirm a release. All twelve admission checks remain in effect.

V01 requires a successful account check in the installed menu bar application.
After separate approval, verify the intended account and reading against Google.
Check the displayed source, balance, rate, count and age. Check that no runtime command occurs.
The application and daemon require IPC version 2. The ledger uses schema version 4.

## Working copy

Local commit `c5bcdd5` contains the parser correction and its regression test.
The remaining changes share the checkout with earlier work, including the untracked Swift package and the removal of the terminal interface.
No push occurred.

| Release work | Paths relative to the repository root |
|---|---|
| Protocol and ledger | `crates/ultra-contract/src/lib.rs`, `crates/ultra-store/src/{lib,migrations,monitor,snapshot,writer}.rs`, `crates/ultra-store/migrations/0004_colab_monitor.sql` |
| Daemon and account adapter | `crates/ultra-control/src/{bin/ultra_bench,bin/ultra_daemon,colab,collectors,ipc,lib,monitor,pwa,reaper,runtime}.rs`, `crates/ultra-control/src/{colab_observe,test_colab_observe}.py` |
| Engine and CLI | `crates/ultra-engine/src/service.rs`, `crates/ultra-cli/src/main.rs` |
| Swift application | `apps/UltraCockpit/Sources/UltraCockpit/{CockpitStore,ColabPanel,PopoverView}.swift`, `apps/UltraCockpit/Sources/UltraCockpitCore/{ColabMonitor,Models,SafetyEngine}.swift` |
| Tests, packaging and instructions | `apps/UltraCockpit/Tests/UltraCockpitCoreTests/{ColabMonitorTests,ContractDecodingTests,ShmAndIpcIntegrationTests}.swift`, `apps/UltraCockpit/build_app.sh`, `README.md` |

<details>
<summary>Repository state before the handoff commit</summary>

```text
repository: /Users/shriramsunder/Projects/ultra-cockpit
branch: main; no upstream
changed paths: 67
  M .gitignore
   M Cargo.lock
   M Cargo.toml
   D DESIGN_RUBRIC.md
   D GALLERY.md
   M README.md
   M crates/ultra-cli/Cargo.toml
   D crates/ultra-cli/src/gallery.html
   M crates/ultra-cli/src/main.rs
   M crates/ultra-contract/src/lib.rs
   M crates/ultra-control/src/bin/ultra_bench.rs
   M crates/ultra-control/src/bin/ultra_daemon.rs
   M crates/ultra-control/src/colab.rs
   M crates/ultra-control/src/collectors.rs
   M crates/ultra-control/src/ipc.rs
   M crates/ultra-control/src/lib.rs
   M crates/ultra-control/src/pwa.rs
   M crates/ultra-control/src/reaper.rs
   M crates/ultra-control/src/runtime.rs
   M crates/ultra-engine/src/service.rs
  ... and 47 more
linked worktrees: 0
orch runs: 0
drift check: clean

c5bcdd5 Reject incomplete or invalid Colab usage readings
1898646 Frontier backend hillclimb (Waves 1–3b): 13/13 targets met
8a2355a Close Round 3 sign-off conditions: offline balance guard, quota allocation legend, and Checks status copy
17f31d5 Iteration 3.2: panel spacing, honest stale balances, aligned GPU scale, 10-frame review export, and bench verification
6811011 Iteration 3.1: crisper tracks, Mono arc stipple, shared balance and check helpers, packed footer
```

</details>
