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
| 02 | Visual economy | 10 | Home gives one primary action. It separates a stop request from the next job check. System hides passed checks until you press `a`. |
| 03 | Visual identity | — | The five pairs below need owner scores. |
| 04 | Precision during updates | 10 | A one-cent change in hourly cost affected one cell. A monthly cost change affected only the cost and the amount left. Job and project selections survived row changes. |
| 05 | Terminal access | 10 | 11 screens × 6 formats × 3 themes × 2 character sets. The tests also checked 56 combinations near layout limits and all four pages at 64×12, 110×15 and 108×26. |
| 06 | Speed | 10 | All four time limits and the 60-second idle test passed. |
| 07 | Keyboard control | 10 | The tests found the first issue, project costs and a benchmark. Esc restored the project selection. K opened the stop dialog. |
| 08 | Control integrity | 10 | The tests covered demo isolation, stale data, target changes, paste, keystroke repetition and release confirmation. |
| 09 | After an interruption | 10 | A 600-second sleep test gave the previous GPU status, unknown job status, UTC time, possible rate and next step. |
| 10 | Preview of a change | 10 | The preview showed 18.711 CU/h, or 0.711 CU/h above the limit. The G4 rate stayed 1.566 CU/h below the limit. The preview made no changes. |

The scores for measures 02 and 04 include a visual inspection by the implementer.
The [display tests](crates/ultra-tui/tests/visual_matrix.rs) use Ratatui buffers.
The [terminal tests](fixtures/tui/terminal.py) use a private socket.
They also cover the first read failure, a lost connection and reconnection.
The 110×15 test starts demo 07 directly in a short terminal.
The test also checks that a hidden confirmation cannot send a stop request at 64×11.
At 64×12, the confirmation shows both job IDs and the controls.
The 108×26 test opens System with `2`. It checks the full list, audit details, all four pages and help.
A separate test used a temporary SQLite ledger and the release daemon with HTTP off.
It rejected three incorrect lists of lease IDs. The two selected leases stayed in `STOP_REQUESTED` without provider confirmation.
No test used a live Colab runtime.

## Terminal output time

The M3 Max ran the original four-page release at 120×36. The times end at the pseudoterminal.
They exclude physical screen display time.

| Test | Trials | 95th percentile (ms) | Limit (ms) |
|---|---:|---:|---:|
| First demo frame | 100 | 13.337 | 50 |
| Tab change | 1,000 | 0.328 | 16 |
| Tab change during a 250 ms wait | 100 | 0.308 | 50 |
| Resize from 80×24 | 100 | 0.405 | 50 |

The first frame test used demo `07`. It excludes the time for a live service to reply.
The test socket held a refresh open for 250 ms. The tab changed before the reply in all 100 trials.
The fixed demo sent no bytes or daemon commands in 60 seconds.
An earlier run missed a resize immediately after launch.
The CLI now registers the resize handler before the first frame.
A separate test passed all 150 immediate size changes from 80×24 to 108×26.

The short-window release also passed 100 direct launches of demo 07 at 110×15.
The 95th percentile for the first frame was 3.866 ms after three warm-up runs.

## Reader test and visual pairs

Use the [release commands](README.md#quick-commands) to generate the gallery.
Open `target/gallery.html` locally. Select **Start the three-second test**.
Record the status and the next step after each screen disappears.
Four of five readers must give the correct response for each screen.

The pairs use the same data at 120×36. The comparison hides the name and varies the position of each version.
The images show terminal cells from `1cd0851` and the current Rust build.
The new images omit empty rows below the last control.
The gallery includes 288 main views and 126 detail views across six sizes and three themes.
Select screen 07 to compare Home, Jobs, Usage, System and all checks with the same data.
Select **Show details** on screen 03, 07 or 09.

| Screen | View A | View B |
|---|---|---|
| Ready | [A](fixtures/tui/view-1a.png) | [B](fixtures/tui/view-1b.png) |
| Usage measurement (G11) | [A](fixtures/tui/view-2a.png) | [B](fixtures/tui/view-2b.png) |
| Stop request | [A](fixtures/tui/view-3a.png) | [B](fixtures/tui/view-3b.png) |
| Balance check | [A](fixtures/tui/view-4a.png) | [B](fixtures/tui/view-4b.png) |
| Offline | [A](fixtures/tui/view-5a.png) | [B](fixtures/tui/view-5b.png) |
