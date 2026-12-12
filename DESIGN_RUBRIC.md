# Ultra cockpit | TUI scorecard

The operator must see what changed, which leases can cause more charges, and what to do next.
The owner gave the first display **3/10** for appearance. The full score is unknown.

## Ten measures

Each row has five checks. Give two points for a satisfactory result and zero for an unsatisfactory result.
Use `—` for an unknown result. Record the screen, measurement or test record for each result.
Calculate the total only when all 50 results are available.

| ID | Measure | Five checks for 10 points |
|---|---|---|
| 01 | Three-second test | Show each of five screens for three seconds. Hide the screen. For each screen, four of five readers must identify the status and what to do next. |
| 02 | Visual economy | One primary message. A maximum of one accent color. One summary for all good gates on the first screen. No duplicate status lines. The cause is a maximum of two rows from the problem. |
| 03 | Visual identity | Compare the same five screens in pairs with version `1cd0851`. Hide names and logos. Randomize left and right positions. For each pair, the owner must prefer the new screen and give it 9/10 or more for a simple, modern appearance. |
| 04 | Precision during updates | Align numbers to the right. Show units. Keep columns in position. Keep the selection on the same item. Keep unrelated cells unchanged when one value changes. |
| 05 | Terminal access | Give one result for each format, 64×16, 80×24, 120×36 and 160×48. Status, cause, target and controls must stay clear in dark, light and monochrome modes. For the fifth check, use ASCII in all four formats. |
| 06 | Speed | First frame ≤50 ms. Tab change ≤16 ms. Tab change ≤50 ms during a 250 ms wait for the daemon. Resize ≤50 ms. No output for 60 seconds with constant data and time. |
| 07 | Keyboard control | Show the first gate problem with one keystroke. Show the selected owner's costs with a maximum of two keystrokes. Find a known record by title. Select the previous item again with Esc. Open the stop dialog with one keystroke. |
| 08 | Control integrity | Demo mode sends no commands to the daemon. Stale data cannot give a current `ALLOW` indication. The daemon accepts only the targets that the operator saw and selected. Paste and automatic keystroke repetition cannot cause a stop. The display shows release only after provider confirmation. |
| 09 | After an interruption | After a simulated sleep, show the previous status, the change, its time, the possible charge rate and the next necessary step. Check each fact against the audit record. |
| 10 | Preview of a change | Before a GPU change, show the new total rate, the difference from the limit, the decision and an alternative that satisfies the limit. Check that the preview makes no changes to the ledger or the leases. |

## Test conditions

Use [demo screens](crates/ultra-tui/src/fixtures.rs) 02, 03, 07, 08 and 09 for checks 01 and 03.
The correct responses are to continue, get a new G11 rate sample, wait for release, get a new balance and reconnect.
Use all 11 screens for checks 02, 04 and 05. Record the worst result for each check.
Use a private test socket for all input tests. Keep the live daemon and ledger out of the test.

For speed, use the release binary at 120×36. Measure from launch or input to the last byte of the frame at the pseudoterminal.
Use the 95th percentile of 100 or more trials for each time measurement. Use a different test for screen display time.

For check 10, keep the TPU v5e-1 active. A change from G4 to A100-80G increases the rate from 16,434 to 18,711 mCU/h.
The rate is 711 mCU/h above the limit. The [admission tests](crates/ultra-domain/src/admission.rs) reject the change.
The G4 configuration stays 1,566 mCU/h below the limit. All other admission checks apply.

**Minimum score** — 9/10 for each measure. Each check gives zero or two points, so all five checks must give a satisfactory result.
A high total cannot compensate for a lower score on one measure.

## Observations at `1cd0851`

The shutdown screen at 120×36 showed `PASS` 11 times. At 160×48, screen 03 showed the G11 selection on row 17 and its explanation on row 41.

On an M3 Max, demo 07 gave these 95th percentile times at 120×36.

| Measurement | Trials | Time (ms) |
|---|---:|---:|
| Launch to first frame | 100 | 3.851 |
| Change between Budget and Gates | 1,000 | 0.218 |
| Resize from 80×24 | 100 | 0.615 |
| Open Budget during a refresh | 100 | 262.836 |

For the last test, the test socket received the refresh command. The test sent `1` and held the socket open for 250 ms without a reply.
In all 100 trials, the tab changed only after disconnection.

**Control defect** — In demos 01 and 04, `K` and then `Enter` sent `RequestStop` with `lease_id: null` to the test socket.
The [protocol](crates/ultra-contract/src/lib.rs) specifies all active leases for this value. No command went to the live daemon.
