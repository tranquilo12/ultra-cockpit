# Ultra Cockpit research compute assessment

15 December 2026 · Discovery review · Mac installation in Dubai

## Executive summary

**Start with a read-only account monitor.** Keep runtime creation off. The menu bar shows `Not tracked` because the Colab command-line interface (CLI) cannot authenticate. The application received no balance from Google.

The local database starts with 1,000 compute units (CU). The published Ultra 5x plan also specifies 1,000 CU per month. These two values do not show the CU available to you today.

| At 17:57:12 Dubai time | Result |
|---|---:|
| Colab balance | Unknown |
| Account consumption rate | Unknown |
| Google runtime count | Unknown |
| Local leases | 0 |
| Safety gates | 2 pass, 10 pending |
| Production admission | Blocked |

**Correct two faults before you start a machine from the menu bar.** The parser can convert a missing assignment count to zero. The ledger can then record an incorrect release for more than one lease. Also, an integrated development environment (IDE) can start a new machine when you try to reconnect.

The first release must show the cause of a connection failure and the last good reading. Before Cockpit controls a machine, it must identify the machine and check its removal. Then Cockpit can transfer an approved project, run an experiment, and get the results.

I did not start a runtime, use CU, change credentials, or change a safety gate. Implementation is subject to your approval.

## Table of contents

1. [Installation and evidence](#1-installation-and-evidence)
2. [Colab balance](#2-colab-balance)
3. [Runtime release](#3-runtime-release)
4. [Google services](#4-google-services)
5. [Compute units](#5-compute-units)
6. [Safety gates](#6-safety-gates)
7. [Runtime control](#7-runtime-control)
8. [Research tools](#8-research-tools)
9. [User journeys](#9-user-journeys)
10. [Costs and corrections](#10-costs-and-corrections)
11. [Proposed releases](#11-proposed-releases)
12. [Long-term capabilities and approval status](#12-long-term-capabilities-and-approval-status)

Select a summary below a heading to show or hide the details.

## 1. Installation and evidence

The Mac application and the daemon exchanged data. The failure occurred before the daemon could record a Colab balance.

<details>
<summary>Review scope and evidence for the installed software</summary>

I examined the working copy on `main` at commit `1898646`. Local changes included the Swift application and removal of the earlier terminal interface. The installed application and the local release executable had the same Mach-O build UUID.

I examined the Rust and Swift source files, SQLite ledger, daemon, installed Google CLI, and Google documentation. I also examined all 17 pages of the [attached guide](/Users/shriramsunder/.t3-voice/userdata/attachments/61282db6-1a50-489f-8364-ebd2ac725dda-4c0929b5-120d-4524-aaaa-6dc10b6a0c0e-pdf.pdf). The SHA-256 digest was the same as that of the [reader edition](/Users/shriramsunder/Projects/reports/2026-12-02-google-ultra-5x-guide/google-ultra-5x-reader.pdf).

| Item | Observation on 15 December 2026 |
|---|---|
| Mac | Apple M3 Max with 128 GiB of unified memory |
| Background process | `launchd` ran `ultra-daemon`. |
| Menu bar | `UltraCockpit.app` connected to the daemon. |
| Colab CLI | Version `0.8.1` |
| Cloud service metadata | Google reported the Colab and Notebook APIs as enabled. |
| Ledger | No Colab balance observation, no local lease, and no pending outbox operation |
| Development tools | Cursor, Visual Studio Code, Antigravity, and Cursor Remote SSH |
| Private network | Tailscale on the Mac |
| Model service | The daemon reported an active Inkling model. |
| Other services | The daemon reported LiteLLM and Prometheus as offline. |

A **runtime** is a machine that the provider assigns to an account. A **lease** is a local authorization with a budget and a time limit. A browser can start a runtime without a local lease.

</details>

<details>
<summary>Confidence in each capability</summary>

**Observed** identifies data from the installation, source code, or records. **Documented** identifies a published interface or product description. **Proposed** identifies work for a subsequent release. **Unverified** shows where more data is necessary.

| Capability | Evidence and confidence |
|---|---|
| Menu bar connection | High. The daemon returned [snapshot 532](#2-colab-balance) through the application protocol. |
| CU collection failure | High. Keychain metadata and the CLI log identify two authentication failures. |
| Incorrect release | High for the [code path](#3-runtime-release). I found no record of a live incident. |
| Runtime creation and deletion | High for the [published API](#4-google-services). Account access is unverified. |
| GPU or TPU supply | Unverified. The CLI shows device types. Only an allocation shows actual capacity at that time. |
| IDE access | High for the [automatic creation risk](#7-runtime-control). Safe attachment is unverified. |
| Remote execution and transfer | High for the installed CLI commands. Cockpit lacks a complete [project workflow](#9-user-journeys). |
| Independent shutdown | High. The [Mac supervisor](#7-runtime-control) cannot act during sleep. |
| Session charges | Low for an exact charge. The interfaces give account data without a charge for each runtime. |
| Agent and iPad access | High for the [local interfaces](#8-research-tools). Remote control without the Mac is unverified. |

I did not test a new sign-in, a remote workload, or a live shutdown. The observations apply to the installation on 15 December 2026.

</details>

## 2. Colab balance

**Keychain had no matching Colab OAuth credential. Google rejected the refresh of Application Default Credentials (ADC).** The daemon found the CLI and the two service flags. The failure occurred before the CLI returned a balance.

<details>
<summary>Two authentication failures and the limits of the diagnosis</summary>

**Colab OAuth.** The Keychain search used service `google-colab-cli` and account `oauth_token`. Keychain returned the message below.

> The specified item could not be found in the keychain.

I found no previous credential file. The [CLI authorization code](/Users/shriramsunder/.local/share/uv/tools/google-colab-cli/lib/python3.14/site-packages/colab_cli/auth.py:293) starts an interactive sign-in. The daemon closes standard input. The CLI cannot receive the authorization code through that input.

**ADC.** I found the authorized-user file. The [ADC code](/Users/shriramsunder/.local/share/uv/tools/google-colab-cli/lib/python3.14/site-packages/colab_cli/auth.py:388) tried to refresh the credential.

| Dubai time | CLI log on 15 December |
|---|---|
| 17:52:51 | The CLI started OAuth authorization. |
| 17:52:51 | The authentication library checked the Cloud SDK credential. |
| 17:52:51 | The CLI tried the ADC refresh. |
| 17:52:52 | Google rejected the refresh. The CLI recorded `invalid_grant`. |

The log contained 393 occurrences of `invalid_grant`. This number is a count of log entries. A single failure can cause more than one entry. The log did not identify the cause of the rejection.

| Possible fault | Result of the check |
|---|---|
| Authentication | The CLI could not read the balance with either method. |
| Account permissions | Google can deny a request after sign-in. The permissions for this account are unknown. |
| Environment | The daemon found the executable. An interactive terminal can accept input that the daemon cannot supply. |
| Network or timeout | The collector stops each command after 10 seconds if it has no result. The log shows a token rejection. |
| Collection | The collector can discard detailed errors and valid readings. |
| Parser | I found no malformed Google response. Section 3 gives the details of a different fault. |
| Interface | Swift hides the initial balance. It does not show the failed stage. |

After sign-in, check account eligibility, data quality, and permission to start a runtime.

</details>

<details>
<summary>From the Google account to the Swift menu bar</summary>

1. The CLI uses Colab OAuth or ADC for the Google account.
2. The [Rust collector](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/collectors.rs:449) looks for `colab` or `google-colab-cli` in `PATH` and `~/.local/bin`.
3. The [command runner](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/collectors.rs:528) tries `colab usage` and `colab --auth adc usage`. It starts with the method that last gave a reading.
4. After authentication, the CLI requests account data. Its [Python model](/Users/shriramsunder/.local/share/uv/tools/google-colab-cli/lib/python3.14/site-packages/colab_cli/consumption.py:20) accepts data only with a balance, an hourly rate, and an assignment count.
5. The CLI prints three lines. The [Rust parser](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/collectors.rs:456) converts the balance and rate to thousandths of a CU.
6. The [service check](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/collectors.rs:618) runs in parallel. The current code keeps the reading only when the two service flags are true.
7. The [collector](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/collectors.rs:870) sends a balance update to the [ledger writer](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-store/src/writer.rs:865). It then sends the telemetry.
8. The [snapshot code](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-store/src/snapshot.rs:529) combines ledger and telemetry data. The [daemon](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/ipc.rs:202) sends JSON through a local socket.
9. The [Swift client](/Users/shriramsunder/Projects/ultra-cockpit/apps/UltraCockpit/Sources/UltraCockpitCore/UnixIpcClient.swift:266) receives the snapshot through interprocess communication (IPC).
10. The [menu bar](/Users/shriramsunder/Projects/ultra-cockpit/apps/UltraCockpit/Sources/UltraCockpit/PopoverView.swift:542) checks `colabBalanceRecorded`. If the value is false, the application shows `Not tracked`.

**Snapshot 532** came from the same JSON subscription that Swift uses. The SQLite ledger and shared memory agreed with the result.

| Field | Value |
|---|---|
| `daemon_connected` | `true` |
| `colab_cli_installed` | `true` |
| `colaboratory_enabled` | `true` |
| `notebook_enabled` | `true` |
| `colab_balance_recorded` | `false` |
| `live_rate_mcu_h` | `null` |
| `active_assignments` | `null` |
| `active_leases` | `[]` |
| `admission_reason` | `Gate G1 PENDING blocks production compute` |

The [initial database migration](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-store/src/migrations.rs:107) inserts 1,000,000 mCU. This value equals 1,000 CU. It gives no evidence of a deposit from Google.

</details>

<details>
<summary>Why Cloud billing works and what the collector must change</summary>

The [Cloud credential code](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/adc.rs:252) can use the Cloud SDK account after an ADC failure. The [BigQuery collector](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/gcp_http.rs:183) read **$1.414535** in gross Google Cloud charges. That figure gives no information about the Colab balance.

The following changes apply to the proposed collector and menu bar.

- A service can be active without an account reading. Record the status of each operation.
- The collector discards CLI errors. Keep the error category and failed stage. Remove sensitive details.
- If the two methods give no result, the collector waits 60 seconds. Use different retry rules for authentication, network, and format errors.
- A disabled Notebook API can hide a valid CU reading. Check the dependency before you reject this reading.
- The collector ignores the result of the balance update. Publish a consistent observation only after the ledger accepts it.
- A refresh sets the grant age to one day. Record the grant date and the observation date in different fields.
- Manual and automatic entries use the same path. Record the source of each value.
- The active lease display uses planning rates. Add the observed account rate as a second value.
- The menu does not show the collector summary. Show the cause, last valid reading, age, and available recovery action.

</details>

## 3. Runtime release

**A missing assignment count can cause an incorrect release confirmation.** The fault can affect all leases in two states. I found this fault in the code. I found no record of a live incident.

<details>
<summary>How a balance alone can cause a false release</summary>

This example shows the [CLI output format](/Users/shriramsunder/.local/share/uv/tools/google-colab-cli/lib/python3.14/site-packages/colab_cli/consumption.py:20). The numbers are examples.

```text
Current balance: 750.00 compute units
Usage rate: 12.88/hr
Active assignments: 1
```

The [Rust parser](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/collectors.rs:456) accepts a balance without the other fields. If it cannot read a rate or a count, it uses these defaults.

```rust
rate_mcu_h: MilliCu((rate_cu_h.unwrap_or(0.0) * 1_000.0).round() as i64),
active_assignments: assignments.unwrap_or(0),
```

Consider a CLI exit with code zero after only the first line. The parser then reports a zero rate and zero assignments. A format change or incomplete output can cause this error.

1. After a sleep interruption, the ledger marks the affected leases `UNKNOWN`.
2. The [provider](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/colab.rs:94) runs `RECONCILE_RUNTIME`. It accepts the zero count as `ReleasedConfirmed`.
3. The [outbox worker](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/colab.rs:257) sends that result to the [ledger](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-store/src/writer.rs:780).
4. The ledger selects each lease in `UNKNOWN` or `STOP_REQUESTED`.
5. It changes each state to `RELEASE_CONFIRMED` and then to `SETTLING`.
6. It acknowledges the outstanding operations and clears the reconciliation flag.
7. After the local interval, a new balance observation can complete settlement.

**Proposed rule**

Do not use a reading with missing fields to release a lease. Keep the missing value unknown. Keep the reservation until the provider data shows that the specified machine stopped.

</details>

<details>
<summary>Why an assignment count cannot identify a machine</summary>

Cockpit owns runtime A. The browser starts runtime B. Runtime A stops. Google reports one assignment. That count cannot identify the active machine.

A different account can report zero assignments while runtime A consumes CU. The application must check the account and the provider resource name together.

| Current risk | Proposed control |
|---|---|
| The [stop command](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/colab.rs:72) uses the local lease ID. | Store the provider identity with the lease before the first connection. |
| CLI exit code zero gives `ReleasedConfirmed`. | Check the named resource independently after the stop request. |
| A retry can use a different authentication method. | Check the account before each request. |
| The worker can acknowledge an operation before the [release transition](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-engine/src/service.rs:106). | Record the result and acknowledgement together. Recover unfinished transitions after a crash. |
| Release and settlement occur in two operations. | Keep the record of each transition. Make each retry safe. |
| The [outbox query](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-store/src/writer.rs:1187) does not select an operation after five tries. | Show an alert. Keep the commitment open. |
| A queued start can survive a stop request. | Cancel the queued start before dispatch. If the daemon sent the request, check for a machine. |

[Section 7](#7-runtime-control) specifies the evidence for release and accounting.

</details>

[Back to the table of contents](#table-of-contents)

## 4. Google services

Google documents a public API for runtime control. The installed CLI uses an internal interface for CU data. The published plan does not show the balance or hardware for this account.

<details>
<summary>Ultra 5x benefits and account restrictions</summary>

The [plan comparison](https://one.google.com/intl/en_us/about/google-ai-plans/), [Ultra benefit conditions](https://support.google.com/googleone/answer/16286513?hl=en), and [Developer Program benefits](https://developers.google.com/profile/help/benefits?hl=en) give these terms for the date of this assessment.

| Published benefit | Necessary account checks |
|---|---|
| 1,000 Colab CU each month | Actual deposit, date, and balance |
| Premium GPUs and extended background execution | Eligible devices and applicable limits |
| TPU access through Colab | Eligible TPU specifications and capacity |
| $40 in monthly developer credits for eligible services | Redemption, billing account, services, and remaining credit |
| United Arab Emirates on the country list | Membership and account eligibility |

Google specifies age, paid membership, family plan manager, and trial conditions. The benefit description refers to web access. Google also documents CLI and API access. I could not check which benefits apply to this account through each interface.

Google can change resource limits and hardware supply. The [Colab FAQ](https://research.google.com/colaboratory/faq.html) gives general limits of 12 hours and up to 24 hours for qualifying Pro+ execution. These limits do not guarantee uninterrupted use for this account.

</details>

<details>
<summary>Public API methods and internal CLI interfaces</summary>

The [Colab REST API](https://developers.google.com/colab/api/reference/rest) is the preferred candidate for runtime control. The interface uses `v1beta`. Account access is unverified.

| Public method | Information or action |
|---|---|
| [`getSubscription`](https://developers.google.com/colab/api/reference/rest/v1beta/TopLevel/getSubscription) | Subscription name and tier. The response does not document CU balances, grant history, or session charges. |
| [`runtimespecs.list`](https://developers.google.com/colab/api/reference/rest/v1beta/runtimespecs/list) | Available specifications and account eligibility |
| [`runtimes.list`](https://developers.google.com/colab/api/reference/rest/v1beta/runtimes/list) | Account inventory, including possible external assignments |
| [`runtimes.get`](https://developers.google.com/colab/api/reference/rest/v1beta/runtimes/get) | A named runtime and its connection information |
| [`runtimes.create`](https://developers.google.com/colab/api/reference/rest/v1beta/runtimes/create) | A request to create a runtime through a long-running operation |
| [`runtimes.delete`](https://developers.google.com/colab/api/reference/rest/v1beta/runtimes/delete) | A request to remove a named runtime |

The creation request supports a UUID version 4 in `requestId` for duplicate protection. The caller can specify `runtimeId`. The [runtime resource](https://developers.google.com/colab/api/reference/rest/v1beta/runtimes) includes short-lived connection data and supports standard Jupyter interfaces.

The [installed CLI client](/Users/shriramsunder/.local/share/uv/tools/google-colab-cli/lib/python3.14/site-packages/colab_cli/client.py:341) uses `GET https://colab.research.google.com/tun/m/ccu-info` for usage. Selection of the public API for the runtime list does not change this behavior.

The CLI also uses internal interfaces for assignment, removal, and SSH. Examples include `/tun/m/assign`, `/unassign`, and `/colab/ssh`. Keep these dependencies inside Google software. Exclude direct requests from Rust and access through browser cookies.

</details>

<details>
<summary>CLI commands, accelerators, SSH, and automated workloads</summary>

Google announced the CLI on [5 June 2026](https://developers.googleblog.com/introducing-the-google-colab-cli/). The announcement includes machine learning, automation, and coding agents. I examined the [official repository](https://github.com/googlecolab/google-colab-cli), the [package listing](https://pypi.org/project/google-colab-cli/), and installed version `0.8.1`.

| CLI operations | Cockpit support at review |
|---|---|
| `usage` and `stop` | Partial collection and stop logic |
| `new`, `sessions`, `status` | No complete creation or inventory workflow |
| `url` and `ssh` | No managed browser or terminal connection |
| `exec`, `exec -f`, `run` | No managed Python or notebook execution |
| `install`, file upload, and file download | No approved project transfer workflow |
| `log` and `auth` | No integrated history or authorization inside the runtime |
| `drivemount` | Current policy excludes Drive mounts. |

The [`run` command](/Users/shriramsunder/.local/share/uv/tools/google-colab-cli/lib/python3.14/site-packages/colab_cli/commands/run.py:371) executes a Python script. Its default timeout measures inactivity without output. It does not limit machine life. A script can finish correctly while the machine stays active. The `exec` command handles notebook files.

The [CLI device list](/Users/shriramsunder/.local/share/uv/tools/google-colab-cli/lib/python3.14/site-packages/colab_cli/client.py:67) and [Cockpit device list](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-domain/src/lease.rs:28) differ.

| Device | Local policy at review |
|---|---|
| CPU | No CPU allocation category |
| NVIDIA T4 and H100 | Missing |
| NVIDIA L4 | Included |
| NVIDIA A100 | Planning value of 80 GB |
| NVIDIA G4 | Planning value of 96 GB |
| TPU v5e-1 and v6e-1 | Included |

An account can be ineligible for a device on the list. An eligible device can be unavailable. After allocation, check the actual device, memory, image, and software before execution.

The [Colab FAQ](https://research.google.com/colaboratory/faq.html) restricts remote control on free managed runtimes without a positive CU balance. Paid access removes some restrictions. The [additional terms](https://research.google.com/colaboratory/tos_v6.html) apply. The [SSH client](/Users/shriramsunder/.local/share/uv/tools/google-colab-cli/lib/python3.14/site-packages/colab_cli/commands/ssh.py:282) supports Ed25519 and selected ECDSA keys. Account permissions and runtime capability apply.

The proposal covers interactive research, debugging, training, inference, and evaluation through supported interfaces. It excludes permanent hosting, public inference servers, third-party reverse tunnels, artificial activity, account rotation, and third-party account access.

</details>

## 5. Compute units

**Show the Google balance, local reservations, and consumption estimate as different values.** The account rate covers all assignments. I found no public interface for the total charge for each runtime.

<details>
<summary>What Google supplies and what Cockpit can calculate</summary>

| Quantity | Source and limit |
|---|---|
| Account balance in CU | Google observation through the CLI. Unknown at review. |
| Hourly rate in CU/h | Google observation for the account at that time. |
| Active assignments | Google account count. It contains no runtime identities. |
| Runtime identity | The public API supplies a resource name. The application must check the account. |
| Device and memory | Compare the requested specification with the actual machine. |
| Session or experiment consumption | Estimate from time intervals, rates, and isolated account changes. |
| Project reservation | Exact local calculation for an approved duration and rate. |
| Time left on the lease | The deadline minus the current time, with a minimum of zero. |
| Affordable runtime | Estimate from available CU and a positive forecast rate. |
| Pending settlement | Possible delayed charges after release. The amount can remain unknown. |
| Final charge by runtime | Unknown without itemized evidence. |
| Expiry and order of use | Unknown without grant records. |

The CLI prints the balance and rate to two decimal places. One CU equals 1,000 mCU in the ledger. Integer arithmetic cannot restore precision that the CLI removes.

The proposed ledger keeps four types of records.

1. **Account observations** include account, provider, source, time, balance, rate, count, validity, and collection status.
2. **Runtime observations** include owner, project, lease, resource name, requested and actual hardware, timestamps, connection, execution, and release evidence.
3. **Reservations** include the project allowance, planning rate, authorized duration, and extra shutdown time.
4. **Consumption and settlement** include estimates, known adjustments, unresolved amounts, and the evidence for each change.

After a failed request, keep the last valid observation with its date and age. Mark it as stale. Do not use zero when the request gives no reading.

</details>

<details>
<summary>Example calculation for a one-hour G4 reservation</summary>

The current [admission calculation](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-domain/src/admission.rs:172) uses a planning rate in mCU/h and time in seconds. The function `ceil` rounds up to a whole mCU.

```text
reserved_mCU = ceil(rate_mCU_per_hour × (job_seconds + shutdown_seconds) / 3,600)

             = ceil(12,880 × (3,600 + 960) / 3,600)
             = 16,315 mCU
             = 16.315 CU
```

**16.315 CU is a local reservation.** Google can charge a different amount. The example uses the minimum allowance after G1 to G3 pass. Before those checks pass, the policy uses 5,400 seconds. These allowances do not authorize a start.

The current policy sets limits of one GPU, one TPU, and 18 CU/h for the two devices together. The [planning rates](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-domain/src/lease.rs:28) give these examples for G11. Each value in the last column equals one sixth of the hourly rate, rounded to three decimals.

| Accelerator | Planning rate in CU/h | 10-minute estimate in CU |
|---|---:|---:|
| A100 | 15.157 | 2.526 |
| G4 | 12.880 | 2.147 |
| TPU v6e-1 | 7.004 | 1.167 |
| TPU v5e-1 | 3.554 | 0.592 |
| L4 | 2.588 | 0.431 |

These estimates exclude setup and shutdown. I did not measure the rates on this account.

</details>

<details>
<summary>Consumption, available CU, and remaining time</summary>

For one isolated experiment, compare the balance before and after the observation period.

```text
estimated CU = opening balance + known additions
             − known unrelated reductions − closing balance
```

Additions include grants and purchases. Unrelated reductions include expired CU. For this estimate, use a period without other consumption. Check each adjustment against the account records. An unknown adjustment reduces confidence.

When runtimes overlap, calculate the estimate for runtime `i` from intervals `k`. Use a rate estimate for that runtime in each interval.

```text
estimated CU for i = sum over k (rate_i,k in CU/h × interval_k in seconds / 3,600)
```

The account rate alone cannot show the charge for each concurrent session. Record the difference as **unattributed consumption** until the data identifies the project.

For a new request, the proposed calculation uses one unit throughout.

```text
available CU = max(0, balance − protected reserve − known expiry exposure
                       − outstanding commitments − unresolved charges)

affordable hours = available CU / forecast CU per hour
```

Do not count the same CU twice. Decrease the outstanding commitment when the charge appears in the account balance. Include the unused allowance of an active run in its budget. Do not include commitments for other runs in that budget.

If the balance is unreliable or the forecast rate is unknown or zero, show **Unknown**. Otherwise, show the shortest applicable time. Compare the project budget, account balance, lease, provider limit, and experiment deadline. Identify the limiting condition.

</details>

<details>
<summary>Ledger defects, grant expiry, and delayed charges</summary>

| Defect | Proposed correction |
|---|---|
| [Settlement](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-store/src/writer.rs:716) adds `reserved_mcu` to `colab_used_mcu` even after an early finish. | Use different fields for the reservation, the consumption estimate, and the unresolved charge. |
| The [project calculation](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-store/src/writer.rs:221) omits active project reservations. | Include concurrent GPU and TPU commitments in the same transaction. |
| Automatic refresh and the manual editor use a grant age of one day. | Keep the age unknown without a deposit record. |
| The transaction checks balance age but omits `colab_balance_recorded`. A new database can pass the age check. | Reject an initial value or manual entry as evidence for automatic admission. |

The [Google FAQ](https://research.google.com/colaboratory/faq.html) gives information about deposits from different subscriptions in one balance. The guide uses a 90-day expiry and first-in, first-out (FIFO) use. I could not check these conditions for the bundled grants.

Keep the 80 CU protective floor and the 40 CU absolute reserve. The 80 CU already includes the 40 CU. Do not reduce the floor on day 83 without grant evidence.

The local settlement rule specifies 1,200 seconds and a subsequent balance observation. This interval alone cannot show that Google applied all charges.

</details>

[Back to the table of contents](#table-of-contents)

## 6. Safety gates

**The current admission rules prevent the first calibration.** The ledger reports passes for G9 and G12. G1 to G8, G10, and G11 show `PENDING`. No gate reports a failure.

<details>
<summary>Why calibration cannot start and what a policy change must cover</summary>

Page 13 of the [guide](/Users/shriramsunder/Projects/reports/2026-12-02-google-ultra-5x-guide/google-ultra-5x-reader.pdf) defines the twelve checks. The [ledger reader](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-store/src/writer.rs:1278) checks the latest result for each gate. It does not check the age of the evidence or a change to the configuration.

The [admission code](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-domain/src/admission.rs:172) blocks a start if `all_12_gates_current` is false. The complete tests for G1, G2, G3, G4, G9, and G11 include remote observations. The 5,400-second allowance cannot remove this dependency. The [provider](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/colab.rs:72) also rejects `START_RUNTIME`.

**Proposed change, subject to approval.** Add a verification operation with its own authorization. Keep production admission closed. The following controls apply to the first test.

- Explicit approval for the live test, one verified account, one specified accelerator, and one runtime.
- A CU reservation and an estimate of possible charges if the machine does not stop.
- A fixed diagnostic program, synthetic data, and no agent or unrelated workload.
- An operator at the Mac, an independent inventory check, and a manual recovery method.
- Evidence for the exact runtime, its removal, and subsequent account observations.

A two-minute connection test is too short for G11. The first approved G11 test must include the full measurement period. Record only the results of that test. Test other hardware when a project specifies it.

</details>

Each check below gives the **proposed scope** of one gate. Each time is an estimate unless the test specifies a minimum. No live gate test took place during this review.

<details>
<summary>G1 · Runtime release time · Pending</summary>

**Purpose and assumption.** Measure the interval between a stop request and release. The initial proposal uses CLI success as proof of release.

**Scope.** Keep this check for all managed Colab runtimes.

**Test.** Record when Google accepts deletion. Check the named runtime and the account inventory. Record the times of subsequent rate and balance changes. Do the test in different conditions before you give a range of release times.

**Time and cost.** The estimate is a few minutes for each test plus an observation period. CU use can continue until release.

**Failure.** The machine can continue to consume CU while the ledger shows available funds.

</details>

<details>
<summary>G2 · Signal delivery after suspension · Pending</summary>

**Purpose and assumption.** Check whether a suspended process receives a termination signal. The initial proposal uses process behavior to limit machine charges.

**Scope.** Use this check for an orderly stop or a last checkpoint. It is necessary if unattended recovery uses signals.

**Test.** Suspend a test process. Record signal delivery, checkpoint completion, and process exit. Check machine release independently.

**Time and cost.** The estimate is 5 to 15 minutes for each environment. An active runtime consumes CU.

**Failure.** The job can lose work or stop late. The machine can stay active after the process exits.

</details>

<details>
<summary>G3 · Unattended runtime duration · Pending</summary>

**Purpose and assumption.** Estimate how long a machine can operate without an operator. The initial proposal uses one observed cutoff as a permanent upper limit.

**Scope.** Use results for interruption estimates. For unattended work, use a shutdown method that operates without the Mac.

**Test.** Record natural interruptions during approved jobs. Include hardware, account status, execution state, and interruption time.

**Time and cost.** Each observation can take hours and use substantial CU. The [provider limits](https://research.google.com/colaboratory/faq.html) can change.

**Failure.** A job can stop early or continue to consume CU beyond the estimate.

</details>

<details>
<summary>G4 · Network connections · Pending</summary>

**Purpose and assumption.** Identify unexpected services in a restricted batch job. A list of TCP sockets alone cannot prove data isolation.

**Scope.** Keep a policy for each restricted workload. Use a different policy for supported interactive access.

**Test.** Compare the expected connections for the runtime image with actual connections and listening ports. Distinguish an approved client from an unexpected server.

**Time and cost.** The estimate is 1 to 5 minutes for each image, then continuous checks. The checks use machine time and system resources.

**Failure.** An unexpected service can expose data. An incorrect rule can stop legitimate work.

</details>

<details>
<summary>G5 · Cloud Storage uploads · Pending</summary>

**Purpose and assumption.** Prevent unauthorized uploads and replacement of results. The guide specifies a V4 signed upload URL for each job.

**Scope.** Apply the test to signed uploads. An approved direct download can use its own integrity check.

**Test.** Test an approved upload and a duplicate destination. Test an incorrect size, an altered request, and expired authorization. Check the object hash. Google documents a `412` response for an unmet [generation precondition](https://docs.cloud.google.com/storage/docs/request-preconditions).

**Time and cost.** The estimate is 5 to 15 minutes with an available test bucket. Google can charge for storage, operations, and transfer. No Colab runtime is necessary for the first test.

**Failure.** An upload can damage a result, replace a valid object, or exceed its authorization.

</details>

<details>
<summary>G6 · Storage access for long jobs · Pending</summary>

**Purpose and assumption.** Keep storage access during a job of 6 h 5 min. The guide specifies one credential for the full period.

**Scope.** Keep this check for unattended jobs that use external storage. Use limited access with renewal. Google documents [key rotation and signature limits](https://docs.cloud.google.com/storage/docs/authentication/creating-signatures).

**Test.** Test renewal, expiry, a delayed upload, and recovery after renewal failure.

**Time and cost.** Functional checks take minutes. The guide specifies a minimum of 6 h 5 min for the full test. Google can charge for storage and authorization operations. No GPU is necessary.

**Failure.** The job can lose access to checkpoints or fail to upload its final result.

</details>

<details>
<summary>G7 · Gemini Live credentials · Pending</summary>

**Purpose and assumption.** Check a single-use credential with a 15-minute lifetime. The guide makes voice access a condition for Colab use.

**Scope.** Keep G7 for voice only. A local UUID from the daemon cannot show that Google gave authorization.

**Test.** Check token issue, permitted use, rejection of a second use, and expiry. Check the [session start deadline](https://ai.google.dev/gemini-api/docs/ephemeral-tokens) and token expiry independently.

**Time and cost.** The minimum time for the proposed expiry test is 15 minutes. Gemini Live charges can apply. The test uses no Colab CU.

**Failure.** Voice access can fail or continue beyond its authorization.

</details>

<details>
<summary>G8 · Model Context Protocol interfaces · Pending</summary>

**Purpose and assumption.** Check provider tool definitions and local adapters. In the guide, Colab and Notebook compatibility checks must pass before a machine can start.

**Scope.** Check each provider only for agents that use it. Check the authorization of each agent.

**Test.** Compare tool names, schemas, permissions, and errors with the [Colab MCP reference](https://developers.google.com/colab/api/reference/mcp) and [Notebook authentication rules](https://developers.google.com/notebook/docs/authentication).

**Time and cost.** The estimate is 10 to 30 minutes for compatibility checks. Schema inspection uses no CU. Execution tests can use CU.

**Failure.** An agent can send an incorrect request or cause an unintended operation.

</details>

<details>
<summary>G9 · Archive extraction · Pass on the Mac only</summary>

**Purpose and assumption.** Check extraction of dependency archives. The guide specifies `zstd` on the Colab image.

**Scope.** Check only images that use this format. The [current probe](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-gates/src/probes.rs:488) found `zstd` version `1.6.0` on macOS.

**Test.** Extract a known archive on the actual target image. Check the contents.

**Time and cost.** The estimate is a few seconds after the runtime starts. Use an approved allocation. Do not start a GPU only for this check.

**Failure.** The project environment cannot load its dependencies.

</details>

<details>
<summary>G10 · SQLite vector search · Pending</summary>

**Purpose and assumption.** Check local vector retrieval. The guide makes vector search a condition for remote execution.

**Scope.** Keep the check for local vector search only. The [probe](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-gates/src/probes.rs:516) reported Python `3.15.3` without `sqlite_vec`. The guide specifies Python `3.12.3`.

**Test.** Load the extension with the project interpreter. Create a temporary vector index. Check a known search result. An import alone does not test the query.

**Time and cost.** The estimate is 1 to 5 minutes of local CPU time. The test uses no CU.

**Failure.** The local database cannot supply vector search.

</details>

<details>
<summary>G11 · Consumption rate and grant order · Pending</summary>

**Purpose and assumption.** Measure each accelerator for ten minutes. The guide also uses this test to find the order of grant use.

**Scope.** Keep calibration for managed budgets and unattended work. Check grant order independently. A combined balance cannot show FIFO use or a permanent maximum rate.

**Test.** Record the account balance and rate before the workload. Run one isolated workload for ten minutes on the selected device. Record observations during execution and after release. Keep one history for each configuration.

**Time and cost.** The minimum is ten minutes for each accelerator, plus preparation, shutdown, and observation. The billable period can include setup and shutdown. [Section 5](#5-compute-units) gives planning examples.

**Failure.** The application can underestimate the charge or select unsuitable hardware.

</details>

<details>
<summary>G12 · Antigravity quota · Pass for the observed response</summary>

**Purpose and assumption.** Check the unmodified Antigravity client and its quota report. The guide makes the report a condition for Colab access.

**Scope.** Keep an independent check for Antigravity. The [probe](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-gates/src/probes.rs:567) recorded `agy 1.5.31` and four quota groups. The guide specified `1.5.20`.

**Test.** Parse a genuine response. Test changed fields, missing fields, and old observations.

**Time and cost.** The estimate is a few seconds to a few minutes. The check uses no Colab CU.

**Failure.** The application cannot show a reliable Antigravity quota.

</details>

<details>
<summary>Which checks apply to each proposed use</summary>

| Use | Applicable checks |
|---|---|
| Interactive GPU or TPU | G1 and G11 for managed use. Apply the interactive G4 policy. Use G2 and G9 when applicable to the workload. |
| Unattended work | G1 and G11, the applicable G2 and G4 checks, G3 risk evidence, and independent shutdown. Apply G9 if necessary. |
| External storage | G5 for signed uploads. G6 for continued access or renewal. |
| Agents | G8 for the selected tools, plus identity, project permission, and all applicable workload checks. |
| Other services | G7 for voice, G10 for vector search, and G12 for Antigravity. |

For each result, record the test data, provider version, configuration, date, and conditions for a new test. Common controls must cover identity, ownership, duplicate requests, project reservations, recovery, and release. A connection must not create a machine.

</details>

[Back to the table of contents](#table-of-contents)

## 7. Runtime control

**A closed terminal does not mean that a machine stopped.** A successful experiment can leave a machine active. A machine can stop before it transfers the results.

<details>
<summary>Identities, ownership, and the complete runtime sequence</summary>

| Record | Identity and purpose |
|---|---|
| Account | Verified provider account for the balance and inventory |
| Project | Local ID for permissions and budget |
| Experiment | Persistent ID for related research runs |
| Run | Unique attempt with its own inputs and results |
| Lease | Local reservation ID with a deadline |
| Runtime | Provider resource name for the actual machine |
| Session | Kernel or session ID for execution state |
| Connection | Temporary ID for the IDE, browser, or terminal |
| Artifact | Version and content hash for a checkpoint or result |

The proposed sequence uses these records.

1. Select the project, workload, hardware, duration, and permitted cost.
2. Check account eligibility, data policy, available budget, and unresolved operations.
3. Store the reservation, request ID, and intended runtime ID in one transaction.
4. Submit one creation request with duplicate protection.
5. Record the provider operation and the runtime resource name.
6. Check the actual hardware, memory, image, and connection capability.
7. Prepare the approved project environment.
8. Start the notebook, interactive session, or experiment.
9. Record progress, device data, consumption, and checkpoints.
10. Continue execution after disconnection only with authorization in the lease.
11. Check the remote state before a reconnect or a repeat request.
12. Save the necessary results before the authorization ends.
13. Request deletion of the named runtime.
14. Check its removal independently.
15. Compare later account readings with the project estimates.
16. Archive the results, configuration, and supporting evidence.

A runtime can contain more than one session. An experiment can include more than one run. Record a browser runtime without a matching lease as external. Do not stop it automatically.

</details>

<details>
<summary>Duplicate requests, timeouts, crashes, and recovery</summary>

| Event | Proposed response |
|---|---|
| Double click or repeated agent request | Return the original operation for identical content. Reject different content with the same request ID. |
| Timeout during creation | Keep the reservation. Check the existing operation and runtime ID before a retry. |
| Daemon crash | Read the saved operation from the ledger. Check the provider state before dispatch. |
| Start request after cancellation | Suppress the old request. Check for an earlier allocation if the first request left the Mac. |
| Sleep or reboot | Mark old observations as stale. Check the inventory after wake or restart. |
| Network failure | Keep the state unknown and retain the possible charge. |
| Expired credentials | Suspend new operations. Keep the recovery record and reservations. Show the account recovery procedure. |
| No GPU capacity | Report the refusal. Use a substitute only with prior authorization. |
| Incorrect device | Block the experiment. Apply the approved shutdown procedure. |
| Terminal failure | Keep the machine record. Check the execution state independently. |
| Incomplete checkpoint | Keep the previous verified version. Show the work at risk. |
| Stop timeout | Keep the request open. Query the named runtime. |
| Repeated stop failures | Show a persistent alert. Keep the reservation until reconciliation. |

</details>

<details>
<summary>Why an SSH or IDE reconnect can start a billable runtime</summary>

The [installed SSH proxy](/Users/shriramsunder/.local/share/uv/tools/google-colab-cli/lib/python3.14/site-packages/colab_cli/commands/ssh.py:609) contains this branch.

```python
if session and not _session_exists(session):
    return _auto_create_session(
        gpu, tpu, name=session, high_mem=high_mem
    ), True
```

The proxy can create a runtime when the requested alias is absent. A deleted runtime, a removed local record, or a different session store can cause this condition. An IDE can reconnect automatically. An interactive SSH request without a name can also create a runtime if the store is empty.

A check before connection cannot prevent a change between that check and the connection. The connection operation itself must have no authority to create a runtime.

Do not generate persistent aliases for the normal proxy mode. Defer managed Remote SSH until a connector can enforce attachment to an existing runtime only. First offer verified browser, notebook, and execution access.

</details>

<details>
<summary>Four separate confirmations for shutdown and accounting</summary>

| Display state | Evidence |
|---|---|
| 1. Stop requested | The ledger contains the request for the correct account and resource. |
| 2. Provider accepted | Google accepted deletion of that resource. |
| 3. Runtime released | A new authenticated lookup confirms removal. Check the complete account inventory as well when available. |
| 4. Accounting reconciled | Later usage observations meet the accounting rules. The ledger retains any unexplained amount. |

The [MCP reference](https://developers.google.com/colab/api/reference/mcp) describes connection failures after credentials expire. A proxy `404` alone cannot prove removal. The [CLI state code](/Users/shriramsunder/.local/share/uv/tools/google-colab-cli/lib/python3.14/site-packages/colab_cli/common.py:133) can remove aliases. Some authentication failures can also produce an empty list when the local store is empty.

If the target was the only consumer, a subsequent zero account rate supports the release evidence. Other runtimes can keep the rate above zero. Compare the change with the remaining inventory. Without an itemized charge, the cost of one runtime can stay unknown.

</details>

<details>
<summary>Interactive work, supervised experiments, and independent training</summary>

The [engine](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-engine/src/service.rs:139) and [daemon](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/reaper.rs:1) detect sleep and reboot events. They keep the state for reconciliation. I found no automatic action that deletes the provider runtime at lease expiry.

The [consumer creation API](https://developers.google.com/colab/api/reference/rest/v1beta/runtimes/create) does not specify a machine expiry that the caller can set. A sleeping Mac cannot send a shutdown request.

- **Interactive work.** The operator stays available. The Mac controls the lease and requests shutdown.
- **Supervised experiment.** The Mac stays awake. Make sure that execution continues after terminal loss. The supervisor checks progress, saves checkpoints, and requests shutdown after completion.
- **Independent training.** A provider or independent controller enforces the deadline. The job saves verified checkpoints outside the machine. The two operations continue without the Mac.

[Google Cloud Batch](https://docs.cloud.google.com/batch/docs/create-run-job-gpus) supports GPU jobs, [task time limits and retries](https://docs.cloud.google.com/batch/docs/set-timeouts). [Infrastructure charges](https://cloud.google.com/batch/pricing) can apply. A task timeout alone cannot guarantee a final bill.

Before use of a remote Colab controller, check credential protection, subscription terms, availability, and shutdown. A disconnected Colab job can stop unexpectedly.

</details>

## 8. Research tools

Keep the Swift menu bar and the Rust daemon. Use the menu bar for status and short actions. Use a second Mac window for experiments, files, logs, and comparisons.

<details>
<summary>Responsibilities and independent status records</summary>

The Rust backend uses integer CU calculations, lease states, and a single SQLite writer. It includes an audit sequence and a durable outbox. It also supports sleep detection, IPC, snapshots, project budgets, and data classification.

| Component | Proposed responsibility |
|---|---|
| Swift menu bar | Balance, observed rate, reservations, time left, active work, alerts, connections, and stop requests |
| Research window | Detailed experiments, logs, progress, files, comparisons, and history |
| Rust daemon | Check callers, authorize commands, and coordinate each operation |
| Domain model | Calculate reservations and enforce admission, budget, and state rules |
| SQLite ledger | Retain identities, observations, requests, decisions, and results |
| Colab API adapter | Examine eligibility, create a runtime, read inventory, and request deletion |
| CLI adapter | Read CU and perform approved CLI operations |
| Local adapter | Run M3 Max jobs and report memory pressure and model service status |
| Google Cloud adapter | Check eligible jobs, cost inputs, resource limits, and deadlines |
| Environment manager | Check dependency locks and prepare compatible software |
| Artifact manager | Control transfer, check integrity, and retrieve results and checkpoints |
| Execution supervisor | Track progress, detect interruptions, cancel work, and coordinate recovery |
| CLI and MCP interfaces | Enforce the permissions of each agent and project |
| iPad interface | Authenticate the user and limit remote actions |

Swift, the CLI, MCP, and the iPad must use the same authorization decision. Keep detailed experiment controls out of the 344-point menu.

Keep five status records. A run can finish before the artifact upload or settlement.

| Record | Example states |
|---|---|
| Runtime | Requested, active, stop requested, released, unknown |
| Experiment | Queued, preparation, execution, complete, failed, interrupted |
| Connection | Connected, disconnected, expired |
| Artifact | Pending, uploaded, verified, recovered |
| Accounting | Reserved, estimated, settlement pending, reconciled, disputed |

</details>

<details>
<summary>Project preparation and approved file transfer</summary>

For example, `TPSExperiments` can specify an inference test, a model revision, an evaluation subset, and a list of expected results. For a CUDA test, use a compatible GPU with sufficient memory. For a local test, use compatible Mac software.

1. Select the Git revision and any approved local changes.
2. Check the entry point, imports, input list, output paths, and checkpoint format.
3. Use a small local input if the software supports it.
4. Check Python, the lockfile, model revision, memory, disk, and transfer sizes.
5. Check the target device, CUDA version, driver, and architecture where applicable.
6. Show each file, its hash, and the total byte count before transfer.
7. Transfer only the approved snapshot. Use incremental transfer when the provider supports it.
8. Check each returned artifact against the expected file list and hash.

Keep credentials, Keychain data, private keys, environment files, restricted inputs, and unrelated files on the Mac. Apply the [data destination rules](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-domain/src/taint.rs:130) to interactive work, agents, and external checkpoints.

Use [uv](https://docs.astral.sh/uv/concepts/projects/sync/) for locked Python environments. I found no files in `py/capsules` or `py/wheelhouse`. Measure setup time and CU before you prepare the four wheel collections in the guide.

</details>

<details>
<summary>Experiments, device data, and useful progress</summary>

| Experiment | Measurements or evidence |
|---|---|
| Inference | Time to first token, decode rate, end-to-end latency, visible output, and quality |
| Batch size comparison | Throughput, memory use, and the first failed size |
| Quantization | Quality, memory, and speed against the same baseline |
| Speculative decoding | Acceptance rate, verification work, and end-to-end speed |
| Fine-tuning | Configuration, loss, validation results, training steps, and checkpoints |
| Evaluation | Each completed case and each failure |
| Kernel comparison | Device, software versions, numerical checks, and timing |
| Reproduction | Original inputs, settings, and any environment differences |

Use [NVIDIA telemetry](https://docs.nvidia.com/deploy/nvidia-smi/index.html) for device memory, utilization, temperature, and power where available. Use supported framework and profiler data for TPUs. Record system memory, disk use, logs, progress, throughput, loss, and the last verified checkpoint.

Estimate completion time from recent samples and comparable runs. Keep the observation time with each result. If a sensor is unavailable, show an unknown value.

Low GPU utilization alone cannot identify an abandoned job. Check preparation, data access, evaluation, checkpoint writes, synchronization, and requests for input. Alert the operator after an approved interval without progress. Use automatic shutdown only if the lease authorizes it.

</details>

<details>
<summary>Recovery, project history, and hardware selection</summary>

A [PyTorch checkpoint](https://docs.pytorch.org/tutorials/beginner/saving_loading_models.html) can include model, optimizer, and scheduler state. Also keep the step, epoch, random number state, data position, configuration, and environment.

Keep the previous verified checkpoint until its replacement passes an integrity and restoration check. A file on the runtime alone cannot survive deletion. Show the last save attempt and the last recoverable version in different fields.

Project history must distinguish reserved CU, estimated use, failed attempts, and unattributed consumption. Record the confidence of each estimate. Compare CU per successful evaluation, million accepted tokens, and completed training step.

Include preparation time, transfer time, time to the first useful result, and work since the last checkpoint. Keep failures alongside successful results.

| Workload | First candidate and reason |
|---|---|
| Restricted evaluation, correctness tests, and analysis | M3 Max for local data and immediate access |
| Interactive single-stream inference | M3 Max if compatible, to avoid transfer and setup |
| CUDA kernels and large batches | Eligible Colab GPU after memory and throughput checks |
| TPU experiments | Eligible Colab TPU with compatible software |
| Long unattended training | Eligible managed job with independent supervision |

Apply data and license restrictions first. Then check hardware, software, memory, duration, preparation, transfer, budget, and recovery. Use measured project history to compare eligible machines. The guide alone cannot identify the best machine.

</details>

<details>
<summary>Controlled agent access and remote access from an iPad</summary>

The application defines [seven MCP tools](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/mcp.rs:19). Its [manifest handler](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/pwa.rs:246) checks eligibility and returns acceptance. It does not execute the remote workload.

The proposed interface lets an identified agent examine availability, estimate cost, prepare an approved project, and request compute. Execution can start only with a valid lease and an approved manifest. Limit progress data, results, and stop requests to authorized projects and owned jobs.

Only a person can approve a budget increase. Execution agents must have no access to credential changes or verification evidence changes. An agent with unrestricted provider credentials can start machines outside Cockpit. In this condition, MCP alone cannot prevent excess charges.

The [daemon listeners](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/bin/ultra_daemon.rs:48) use `127.0.0.1`. Port `4010` handles Live tokens. Port `4011` handles MCP. Port `4012` supplies snapshots, server-sent events, and emergency stop.

I could not check a complete iPad application, Touch ID, or monitoring without the Mac. [Tailscale Serve](https://tailscale.com/docs/features/tailscale-serve) can supply private HTTPS and identity information. The application must check each permission.

The proposed iPad view shows the run, device, progress, budget, time, checkpoint age, alerts, and last contact. It can request a checkpoint or stop. If the Mac is offline, the iPad must connect to a different controller or a provider service.

</details>

<details>
<summary>Existing tools and additional research capabilities</summary>

| Existing tool | Work that Cockpit can reuse |
|---|---|
| [Colab REST API](https://developers.google.com/colab/api/reference/rest) and [CLI](https://github.com/googlecolab/google-colab-cli) | Inventory, lifecycle requests, CU observations, execution, and transfers |
| [Colab extension for VS Code](https://github.com/googlecolab/colab-vscode/wiki/User-Guide) | Notebook kernels, resources, files, and experimental terminal access where ownership permits it |
| [Colab MCP](https://developers.google.com/colab/api/reference/mcp) and [Jupyter Server](https://jupyter-server.readthedocs.io/en/latest/developers/rest-api.html) | Execution IDs, recovery, kernels, sessions, and file operations |
| [uv](https://docs.astral.sh/uv/concepts/projects/sync/) and [MLflow Tracking](https://mlflow.org/docs/latest/tracking/) | Locked environments, parameters, metrics, and compatible artifact records |
| [NVIDIA tools](https://docs.nvidia.com/deploy/nvidia-smi/index.html) and [Cloud Storage](https://docs.cloud.google.com/storage/docs/request-preconditions) | Hardware data and conditional writes for approved artifacts |
| [Cloud Batch](https://docs.cloud.google.com/batch/docs/create-run-basic-job) and [Tailscale Serve](https://tailscale.com/docs/features/tailscale-serve) | Managed jobs and private access to an available Mac |

Keep notebook editing, terminal emulation, package management, and general experiment tracking in the existing tools.

These functions can prevent duplicate work.

- **Replay.** Keep the Git revision, local patch, model version, dataset hashes, dependencies, hardware, and evaluation settings.
- **Run comparison.** Show what changed in the model, environment, quality, memory, speed, and estimated CU.
- **Queue.** Reuse a compatible approved runtime. Release it when no eligible work remains. Do not replace a lost runtime automatically.
- **Local checks.** Test configuration and a small input before paid execution. Reserve CUDA checks for suitable hardware.
- **Progress checks.** Distinguish an interruption from preparation, a checkpoint write, or a request for input.
- **Budget checks.** Estimate a parameter sweep from a small trial. Stop a branch only if the approved acceptance rules specify this action.
- **Research records.** Export reproduction instructions, environment details, metrics, plots, logs, checkpoints, failures, and accounting confidence.

</details>

[Back to the table of contents](#table-of-contents)

## 9. User journeys

Each journey shows a proposed function. The acceptance tests are targets. I did not run them on a live account.

<details>
<summary>A · Start a GPU runtime and connect through an IDE</summary>

1. Open the menu bar.
2. Select the project and an eligible GPU.
3. Check the reservation and maximum duration.
4. Start the runtime.
5. Wait for hardware and environment verification.
6. Open the IDE.
7. After a connection failure, reconnect to the same runtime.
8. Request shutdown when the work ends.

**Available now.** The Mac has the menu bar, ledger, CLI, Cursor, and Visual Studio Code. The lease rules block production starts.

**Missing.** Hardware list, runtime creation, ownership record, and a connector that cannot create a machine.

**Dependencies and risks.** Check the account, admission policy, G1, and applicable calibration. Test capacity refusal, duplicate requests, the wrong device, and expired connection credentials.

**Acceptance.** One approved request creates at most one runtime. Ten consecutive reconnect tests create zero additional runtimes. The IDE reports the verified hardware. The stop operation removes only the named runtime.

**Assessment.** The public API supports the proposed creation workflow. For managed Remote SSH, a safe connector is necessary.

</details>

<details>
<summary>B · Send a project, run an experiment, and retrieve results</summary>

1. Select the repository and experiment entry point.
2. Check the file list and dependencies.
3. Run the local compatibility checks.
4. Select the target machine.
5. Submit the experiment.
6. Monitor output, progress, and consumption.
7. Retrieve the results.
8. Check the hashes.
9. Request runtime removal.

**Available now.** The CLI supports transfers and Python execution. Cockpit has project budgets and data rules.

**Missing.** Project manifest, environment preparation, execution supervision, and artifact records.

**Dependencies and risks.** Check ownership and the transfer method. Test a missing dependency, incompatible CUDA version, interrupted upload, and incomplete result.

**Acceptance.** All transferred files are on the approved list. All result hashes match. A duplicate request cannot execute a completed attempt again.

**Assessment.** This workflow offers the greatest immediate research benefit after reliable monitoring and runtime control.

</details>

<details>
<summary>C · Start a long training job and close the Mac</summary>

1. Select a training configuration.
2. Select independent execution.
3. Check the hardware, storage destination, deadline, and estimated cost.
4. Submit the job.
5. Check the first durable checkpoint and the independent controller.
6. Close the Mac.
7. Examine the result or recovery record when you return.

**Available now.** The ledger contains project rules and local recovery state.

**Missing.** Supervision without the Mac, provider time limits, and durable checkpoint uploads.

**Dependencies and risks.** Use eligible managed compute or a verified independent Colab controller. Test Mac sleep, lost credentials, expired storage access, provider interruption, and a missed deadline.

**Acceptance.** You can monitor the job with the Mac offline. The provider or independent controller enforces the time limit. A restart restores the latest verified checkpoint.

**Assessment.** Managed cloud jobs offer a possible route. I could not check consumer Colab operation without the Mac.

</details>

<details>
<summary>D · Monitor an experiment from an iPad</summary>

1. Open the private dashboard.
2. Check the active run, progress, and last contact time.
3. Examine the latest verified checkpoint.
4. Check the budget and time left.
5. Request an authorized checkpoint or stop.
6. Check the provider result.

**Available now.** The Mac has snapshots, an event stream, an emergency stop endpoint, and Tailscale.

**Missing.** Remote interface, secure transport, device permissions, and command status.

**Dependencies and risks.** Check the runtime identity and controller availability. Test stale data, Mac sleep, lost connections, and duplicate commands.

**Acceptance.** An unauthorized device receives no experiment data. Offline data shows its age. A duplicate command has one effect. Only provider evidence confirms shutdown.

**Assessment.** The first version can use the Mac. For access during Mac sleep, use a different controller.

</details>

<details>
<summary>E · Permit an agent to request compute within a project budget</summary>

1. Set the project, permitted workload, time limit, and reservation limit.
2. Give the agent access to the controlled CLI or MCP interface.
3. Examine the estimate and applicable authorization.
4. Examine the audit record after execution.

The agent checks capacity, prepares the manifest, estimates consumption, and requests a lease. The daemon checks the project and all outstanding commitments. The supervisor requests a stop if authorization expires or the permitted cost becomes uncertain.

**Available now.** The application has tool definitions, lease requests, owner budgets, and data rules.

**Missing.** Agent identity, isolated provider credentials, permission controls, manifest execution, and concurrent reservation checks.

**Dependencies and risks.** Check the runtime controls and supervisor. Test duplicate calls, excessive duration, false project identity, and simultaneous requests.

**Acceptance.** The sum of concurrent reservations stays at or below the approved limit. The agent cannot change its budget, evidence, or credentials. The ledger records each operation.

**Assessment.** Controlled requests are feasible. A local reservation cannot guarantee a final provider charge.

</details>

<details>
<summary>F · Recover after an interruption without an automatic replacement</summary>

1. Open the interrupted run.
2. Wait for the account and runtime checks.
3. If the original runtime is available, reconnect to it.
4. Otherwise, examine the last recoverable checkpoint.
5. Check the remaining budget and unresolved charges.
6. If recovery is possible only on a different machine, authorize a new run first.

**Available now.** The ledger retains lease states, sleep events, and pending operations.

**Missing.** Runtime identity, a checkpoint register, resumable execution, and accurate project accounting.

**Dependencies and risks.** Check ownership and durable results. Test a missing machine, stale local data, an incomplete checkpoint, and repeated recovery requests.

**Acceptance.** Recovery creates no machine without new authorization. It restores the last verified checkpoint and keeps completed evaluation cases. The display shows all unresolved charges.

**Assessment.** Recovery cannot restore unsaved work. Show the elapsed time and completed work since the last verified checkpoint.

</details>

## 10. Costs and corrections

**Keep Colab CU and Google Cloud charges in separate budgets.** Do not buy Cloud capacity automatically if Colab cannot supply a machine.

<details>
<summary>Google Cloud credits, exposure, and spending controls</summary>

The guide proposes $36 for monthly operations and a $4 reserve. The [Developer Program](https://developers.google.com/profile/help/benefits?hl=en) specifies $40 in monthly credits for eligible Ultra 5x services. Check redemption, the applicable billing account, and service eligibility.

[Cloud Billing alerts](https://docs.cloud.google.com/billing/docs/how-to/budgets) do not stop further charges. The [spend-cap documentation](https://docs.cloud.google.com/billing/docs/how-to/budgets-spend-caps) lists selected services, including the Gemini API, the AI platform service, and Cloud Run. The list does not include general Compute Engine infrastructure for Batch. Charges can exceed a supported cap.

The proposed rules specify a different authorization for USD charges.

- Set a maximum duration, resource count, and retry count.
- Estimate infrastructure, storage, and transfer charges before submission.
- Set time limits at the provider. Compare subsequent bills with the estimates.
- Keep the restrictions on Spot machines and Cloud Run GPUs until you approve a policy change.
- Use a different Cloud project only for a specified workload requirement. Six projects do not guarantee six free allowances.

</details>

<details>
<summary>Earlier assumptions that the evidence does not support</summary>

| Earlier assumption | Correction |
|---|---|
| One login fixes the balance. | The OAuth credential is missing. Google rejected the ADC refresh. Permissions are unverified. |
| The ADC file is missing. | I found the file. Google rejected the refresh. |
| The two service flags are necessary for CU data. | The collector imposes this condition. I found no such condition in the CLI source. |
| Only the CLI can start a runtime. | Google documents a public runtime API. |
| A direct Rust request takes about 40 ms. | No benchmark supports this value. The endpoint is internal. |
| Two minutes suffice for all gates. | G11 specifies ten minutes for each accelerator. Other gates have different tests. |
| Production admission permits calibration. | All twelve gates must pass first. |
| Different G4 rates prove surge pricing. | The guide shows different rates. It does not show the pricing method. |
| Planning rates limit Google charges. | They limit local reservations only. |
| CLI exit code zero proves release. | Check the resource independently. |
| Zero assignments identify the released machine. | Check the account and runtime name. |
| SSH reconnect cannot create a machine. | The installed proxy can create a missing session. |
| `colab run` prevents idle charges. | Setup, disconnection, and cleanup failures can extend consumption. |
| A local time limit protects the account during sleep. | The Mac cannot enforce remote deletion during sleep. |
| Twenty minutes proves settlement. | The delay belongs to the local policy. |
| The application knows when the oldest grant reaches day 83. | The refresh path supplies a constant age. |
| All gates protect Colab operations. | Some gates apply to optional or unrelated services. |
| The iPad application is almost complete. | I checked the local listeners only. |
| Local benchmarks prove Cloud reliability. | The benchmark uses a mock provider. |

The [benchmark](/Users/shriramsunder/Projects/ultra-cockpit/crates/ultra-control/src/bin/ultra_bench.rs:646) uses `BenchMockColabProvider`. It recorded **1.43 ms** for local stop dispatch and **3.51 ms** for local settlement unlock. These results do not measure Google deletion time, charge settlement, or availability.

</details>

[Back to the table of contents](#table-of-contents)

## 11. Proposed releases

**Release 1 monitors the account without machine control.** It must show the cause of a sign-in failure when no reading is available. It must issue no request to create or delete a runtime.

<details>
<summary>Release 1 scope and acceptance tests</summary>

The menu bar shows the connection state, account balance, observed rate, assignment count, and age of the last good reading. It identifies manual values, external runtimes, reservations, available project budgets, and the reason for blocked admission.

Show a read-only inventory when the account permits it. Show a time estimate only when the inputs support it. Correct the parser and release logic before the first live allocation.

| Proposed test | Required result |
|---|---|
| Missing OAuth credential | Show the sign-in requirement. |
| Rejected ADC refresh | Identify the ADC error independently. |
| Permission denial, network error, or timeout | Identify the correct failed stage. |
| Missing balance | Reject the reading. |
| Missing assignment count | Keep the count unknown. Do not release the reservation. |
| Invalid rate | Suppress the forecast. |
| Account change | Do not use the previous balance or leases for the new account. |
| External runtime | Identify the external runtime. Keep automatic stop disabled. |
| Provider outage | Keep the last good reading. Show its age. |
| Manual entry | Mark the source. Exclude the value from automatic settlement. |
| Incorrect release evidence | Keep the lease reservation. |
| Daemon restart | Restore observations and unresolved operations. |
| Account refresh | Issue zero creation and deletion requests. |
| Successful authorized sign-in | Show a verified Google reading in the installed menu bar. |

Offline tests cannot show the last result. Before acceptance of Release 1, you must authorize a live account check.

</details>

<details>
<summary>P0 and P1 · Account evidence, safety, and interactive access</summary>

Effort indicates relative engineering work. **Small** means a local change. **Medium** means coordinated changes across components. **Large** includes new responsibilities and integration tests. **Very large** includes independent infrastructure or extensive failure tests. These labels give no delivery dates.

| Priority and work | Dependency and effort | Expected benefit and main risk |
|---|---|---|
| P0.1 · Correct CU diagnostics, parsing, and source records | Current collector · Medium | Explain account failures. CLI formats can change. |
| P0.2 · Correct release and settlement | P0.1 · Large | Prevent incorrect releases and budget errors. Remote state can remain unknown. |
| P0.3 · Read inventory and eligibility | Account authorization · Medium | Identify external or abandoned machines. API access can fail. |
| P0.4 · Revise gate dependencies and evidence rules | Policy approval · Large | Permit a controlled first test. An omitted check can leave a risk. |
| P1.1 · Protect creation against duplicates and target deletion by ID | P0.1 to P0.4 · Large | Control GPU and TPU requests. Google can charge for the allocation. |
| P1.2 · Calibrate one approved device | P1.1 and live approval · Medium | Measure account behavior. The test consumes CU. |
| P1.3 · Attach a browser or notebook | P1.1 · Medium | Enable interactive work. The connector can select the wrong runtime. |
| P1.4 · Check terminal and IDE attachment | P1.3 · Large | Enable remote development. Reconnection can cause unintended creation. |

P0.1 to P0.3 support Release 1. P0.4 is subject to policy approval. P1.1 makes the verification test possible. Production can start only after the applicable checks in P1.2.

</details>

<details>
<summary>P2 to P4 · Research execution, recovery, and independent operation</summary>

| Priority and work | Dependency and effort | Expected benefit and main risk |
|---|---|---|
| P2.1 · Define project manifests and approved transfers | P1.1 · Medium | Repeat a run with the same inputs. A file can disclose restricted data. |
| P2.2 · Execute experiments and collect telemetry | P2.1 · Large | Observe useful progress. The supervisor can lose execution state. |
| P2.3 · Check artifacts and restore checkpoints | P2.2 · Large | Recover interrupted work. Storage access can expire. |
| P2.4 · Compare runs and CU history | P2.2 · Medium | Improve forecasts. Concurrent consumption can prevent attribution. |
| P3.1 · Control CLI and agent execution | P2.3 · Large | Delegate approved work. An agent can receive excessive authority. |
| P3.2 · Add authenticated iPad access | P2.2 · Medium | Examine work remotely. The controller can go offline. |
| P3.3 · Select local or remote hardware | Project measurements · Large | Use compatible hardware efficiently. Estimates can be incorrect. |
| P4.1 · Add independent managed training | External storage and financial approval · Very large | Continue after Mac sleep. Cloud charges and interruptions remain possible. |
| P4.2 · Queue experiments, replay runs, and export evidence | Applicable P2 to P4.1 capabilities · Large | Reduce repeat work. Integration complexity can increase. |

Prioritize the complete project workflow and recovery before further local performance optimization. I did not measure remote allocation, preparation, execution, or recovery time.

</details>

## 12. Long-term capabilities and approval status

The objective is to repeat an experiment on the M3 Max, Colab, or eligible Google Cloud resources. Each run retains its configuration, results, recovery state, and cost evidence.

<details>
<summary>Example of a complete research session</summary>

You open a research repository in Cursor. Cockpit shows the last successful run, incomplete evaluations, hardware requirements, and project allowance.

You select a throughput test. Cockpit checks the local inputs and compares previous M3 Max results with eligible remote devices. It includes preparation and transfer time in the estimate.

You authorize one run. Cockpit verifies the hardware and transfers the approved changes. It prepares the environment. You examine the experiment through the IDE. The menu bar shows progress, observed consumption, checkpoint age, and estimated time left.

You add a larger evaluation. The queue reuses the environment if the lease permits it. The program saves each completed case. You check progress on the iPad through an available controller.

If the experiment stops early, Cockpit identifies the last recoverable result. After completion, it retrieves the artifacts and checks their hashes. It requests removal of the named machine. Later account readings support reconciliation.

You compare visible output, quality, throughput, memory, latency, and estimated cost with the previous model. An agent can use this record to propose another experiment. For training without the Mac, get approval for that job. Use durable checkpoints and an external deadline.

</details>

<details>
<summary>Product decisions that remain open</summary>

**Checkpoint location.** The recommendation permits private external storage for approved projects with a file list and retention period. Google can charge for storage and transfers. Restricted data stays on the Mac. A Mac-only policy limits recovery to the last verified local copy.

**Independent paid compute.** The recommendation permits eligible Google Cloud jobs under a separate USD budget and provider time limits. Approved durable storage is necessary. A Mac and Colab policy keeps paid Cloud execution off. Disconnected Colab work remains interruptible.

These recommendations do not give permission to transfer files, change policy, or spend funds.

</details>

The discovery review is complete. Account benefits, hardware capacity, live charges, safe IDE attachment, and unattended reliability are unverified.

**Approval covers the document outline only.** This assessment does not authorize implementation, live authentication tests, calibration, or resource allocation.

[Back to the table of contents](#table-of-contents)
