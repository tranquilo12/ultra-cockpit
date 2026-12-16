# Ultra Cockpit · Release 1 verification · 16 December 2026

Release 1 read 1,400.00 compute units (CU) from Google on this Mac.
The live Swift panel test passed, but the Mac control tool could not open the installed menu.

## Resume here

Read [Release 1 acceptance tests](ULTRA_COCKPIT_ASSESSMENT.md#11-proposed-releases).
The user approved Release 1 and V01, the live account check.
Only direct inspection of the installed menu remains open for V01. No roadmap wave is active.

Run this local check first from the repository root.

```sh
./target/release/ultra status
```

Keep the current checkout. The commits alone do not contain the complete application.
Do not repeat sign-in or installation for the menu check. Runtime control requires separate approval.

## V01 · Live checks on 16 December 2026

The official `colab --auth oauth2 usage` command, the ledger and the Swift panel agreed.
Google reported **1,400.00 CU**, **0.00 CU/h** and **0 active assignments**. A zero rate gives no time estimate.

| Dubai time | Observation |
|---|---|
| 13:57:46 | The installed daemon recorded the first OAuth reading. |
| 14:00:51 | The automatic check returned the same account and values. |
| 14:04:10 | The check timed out. The panel kept the last good balance and its age. It marked the rate and count as unknown. |
| 14:04:59 | The Colab refresh restored the same values. The panel and the ledger both showed an age of 4 seconds at 14:05:03. |

**Menu evidence.** The installed application matched the signed build. Its socket connected to the installed daemon.
A local test linked the release objects for `CockpitStore`, `PopoverView` and `ColabPanel`.
It used live daemon updates and the Colab refresh method. It rendered the Usage tab in light and dark modes.
The test ran in a separate process. The Mac control tool returned `Computer Use server error -10005: timeoutReached` for the installed application.

The local test files are in `target/r1-offline/`. Run the command below to render the latest daemon data without a Google request.

```sh
umask 077
./target/r1-offline/V01Live "$PWD/target/r1-offline"
```

The files `colab-light.png` and `colab-dark.png` show the panel. The prefix `stale-` identifies the last good reading after an error.
When direct menu access works, compare the installed Usage tab with the daemon. Check the source, balance, rate, count and age.

**Sign-in.** Keychain contained no Colab credential. Google rejected the separate Application Default Credentials (ADC) refresh.
The first sign-in helper failed on a list of permissions. A later connection timed out. Neither attempt saved a credential.
Google accepted the identity in the read-only test but rejected the balance request.
After consent, the CLI stored a new OAuth credential in Keychain. It covers identity, email and full Colab access.
The [runtime list](https://developers.google.com/colab/api/reference/rest/v1beta/runtimes/list) and [runtime creation](https://developers.google.com/colab/api/reference/rest/v1beta/runtimes/create) use the same Colab permission.
The check used only account reads. ADC stayed unchanged.

**Inventory.** Google returned `403 SERVICE_DISABLED` for the subscription, runtime list and hardware list.
The error identified the Cloud project for the built-in OAuth client of the CLI. The panel groups these errors under `Permission denied`.
The tier, runtime identities and eligible hardware remain unknown. No Google service configuration changed.

**Installation.** The original application, CLI, daemon and database copy are in `~/.local/share/ultra-cockpit/pre-r1-Old8Hnwf/`.
The existing LaunchAgents started Release 1. The application and daemon use IPC version 2. The ledger now uses schema version 4.
SQLite reported no integrity or foreign key errors. The upgrade retained all 20 previous gate records and all 13 project budgets.
Two gates passed and ten remained pending. Admission stayed blocked. The ledger contained no leases or runtime commands.

## Earlier offline results for R1.1 through R1.7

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
These offline checks preceded the installation and the live account check.

## Limits and next evidence

The monitor uses the Python environment of `google-colab-cli` 0.8.1.
It uses OAuth by default. It uses user ADC only with `ULTRA_COLAB_AUTH=adc`.
The adapter requires a verified Google subject. It does not sign in or switch accounts automatically.
The CLI consumption interface is internal. Google can change it.

The account estimate assumes a constant rate and an 80 CU floor.
Grant expiry, session charges and the time of final settlement remain unknown.
A zero assignment count cannot confirm a release. All twelve admission checks remain in effect.

## Working copy

Local commit `c5bcdd5` contains the parser correction and its regression test.
Local commit `f46fc93` contains the offline verification record. The live check changed only this record in Git.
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
changed paths: 68
  M .gitignore
   M Cargo.lock
   M Cargo.toml
   D DESIGN_RUBRIC.md
   D GALLERY.md
   M HANDOFF.md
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
  ... and 48 more
linked worktrees: 0
orch runs: 0
drift check: clean

f46fc93 Record the offline checks for Ultra Cockpit Release 1
c5bcdd5 Reject incomplete or invalid Colab usage readings
1898646 Frontier backend hillclimb (Waves 1–3b): 13/13 targets met
8a2355a Close Round 3 sign-off conditions: offline balance guard, quota allocation legend, and Checks status copy
17f31d5 Iteration 3.2: panel spacing, honest stale balances, aligned GPU scale, 10-frame review export, and bench verification
```

</details>
