# Terminal review

Eight measures meet the offline criteria. Two measures need human scores.
The owner gave the first display 3/10 for appearance. No owner score is available for the new display.

The [scorecard](DESIGN_RUBRIC.md) gives two points for each of five checks.
The minimum is 9/10 for each measure. Only five satisfactory results give the necessary score.
The total stays open until the reader and owner tests are complete.

## Evidence

| ID | Measure | Score | Result |
|---|---|---:|---|
| 01 | Three-second test | — | Five readers must identify the status and next step on five screens. |
| 02 | Visual economy | 10 | The rate check, stop request and offline views use five or six lines each. Press `i` for details. |
| 03 | Visual identity | — | The five pairs below need owner scores. |
| 04 | Precision during updates | 10 | Rate and reserve columns align with their units. A one-cent change affected one cell. Selection stayed on the same owner after a row change. |
| 05 | Terminal access | 10 | 11 screens × 4 formats × 3 themes × 2 character sets. The tests also checked 56 combinations near layout limits. |
| 06 | Speed | 10 | All four time limits and the 60-second idle test passed. |
| 07 | Keyboard control | 10 | The tests found G11, owner costs and a benchmark by title. Esc selected the previous owner. K opened the stop dialog. |
| 08 | Control integrity | 10 | The tests covered demo isolation, stale data, target changes, paste, keystroke repetition and release confirmation. |
| 09 | After an interruption | 10 | A 600-second sleep test gave the previous GPU status, UNKNOWN, UTC time, possible rate and next step. |
| 10 | Preview of a change | 10 | The preview showed 18,711 mCU/h, 711 above the limit. G4 kept 1,566 mCU/h free. The preview made no changes. |

The scores for measures 02 and 04 include a visual inspection by the implementer.
The [display tests](crates/ultra-tui/tests/visual_matrix.rs) use Ratatui buffers.
The [terminal tests](fixtures/tui/terminal.py) use a private socket.
They also cover the first read failure, a lost connection, reconnection and local access to the three detail views.
A separate test used a temporary SQLite ledger and the release daemon with HTTP off.
It rejected three incorrect lists of lease IDs. The two selected leases stayed in `STOP_REQUESTED` without provider confirmation.
No test used a live Colab runtime.

## Terminal output time

The M3 Max ran the release binary at 120×36. The times end at the pseudoterminal.
They exclude physical screen display time.

| Test | Trials | 95th percentile (ms) | Limit (ms) |
|---|---:|---:|---:|
| First demo frame | 100 | 13.677 | 50 |
| Tab change | 1,000 | 0.409 | 16 |
| Tab change during a 250 ms wait | 100 | 0.378 | 50 |
| Resize from 80×24 | 100 | 0.367 | 50 |

The first frame test used demo `07`. It excludes the time for a live service to reply.
The test socket held a refresh open for 250 ms. The tab changed before the reply in all 100 trials.
The fixed demo sent no bytes or daemon commands in 60 seconds.

## Reader test and visual pairs

Use the [release commands](README.md#quick-commands) to generate the gallery.
Open `target/gallery.html` locally. Select **Start the three-second test**.
Record the status and the next step after each screen disappears.
Four of five readers must give the correct response for each screen.

The pairs use the same data at 120×36. The comparison hides the name and varies the position of each version.
The images show terminal cells from `1cd0851` and the current Rust build.
The new images omit empty rows below the last control.
The gallery includes 144 main views and 36 detail views. Select **Show details** on screen 03, 07 or 09.

| Screen | View A | View B |
|---|---|---|
| Ready | [A](fixtures/tui/view-1a.png) | [B](fixtures/tui/view-1b.png) |
| G11 | [A](fixtures/tui/view-2a.png) | [B](fixtures/tui/view-2b.png) |
| Stop request | [A](fixtures/tui/view-3a.png) | [B](fixtures/tui/view-3b.png) |
| Balance check | [A](fixtures/tui/view-4a.png) | [B](fixtures/tui/view-4b.png) |
| Offline | [A](fixtures/tui/view-5a.png) | [B](fixtures/tui/view-5b.png) |
