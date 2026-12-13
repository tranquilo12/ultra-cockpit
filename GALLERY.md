# Terminal review

Home now groups jobs, budget, checks and recent activity on one screen.
The previous display met eight offline criteria. The new dashboard still needs a reader test and an owner score.
The owner gave the first display 3/10 for appearance. No owner score is available for the new display.

The [scorecard](DESIGN_RUBRIC.md) gives two points for each of five checks.
The minimum is 9/10 for each measure. Only five satisfactory results give the necessary score.
The total stays open until the reader and owner tests are complete.

## Dashboard layout

[KDash](https://github.com/kdash-rs/kdash) puts resource use near the system summary.
[Oxker](https://github.com/mrjackwills/oxker) shows the state and resource use of each container together.
The dashboard uses both methods. Each job stays near its device and rate.
The budget shows amounts and limits together. The checks and activity explain the current condition.

[Orbit](https://github.com/ziuus/orbit-tui) uses keyboard selection to open a panel on the full page.
Ultra keeps `Tab` for page changes. On Home, `j` and `k` select a panel.
The footer shows the destination. Press `Enter` to open it, or press `z` to zoom the focused panel full screen (`z` or `Esc` restores the grid).
Rounded panels (`╭─ … ─╮`, with `+ - |` under `--ascii`) add 1-cell horizontal inner padding on panels `>= 44` columns wide, 2-cell column gutters at `>= 96` columns, and single-row vertical breathing gaps between sections and above the footer on standard and tall terminals (`>= 26` rows) while staying tight on compact windows.
Press `T` to cycle color themes (`Tokyo Night`, `Catppuccin`, `Rose Pine`, `Dayfox`, `Mono`) and `g` to cycle meter styles (`Arc`, `Blocks`, `Dots`).
The active tab has a solid background. A highlight connects the selected row with its values.
The bars compare maximum rates or recorded amounts with their limits, and a stale or settling Colab balance never renders as current green funds.
System also shows how many of the 12 checks passed with unified red/amber/green severity across borders, bars and labels.

Run `./target/release/ultra tui --demo` for two jobs. Press `]` to see a stop request.
Press `]` again to see the balance check. Press `[` to go back.
Each example uses a fixed set of data. The keys change the example without a service request.

## Evidence

| ID | Measure | Score | Result |
|---|---|---:|---|
| 01 | Three-second test | — | Five readers must identify the status and next step on five screens. |
| 02 | Visual economy | 10 | Home separates the status, jobs, budget, checks and events. System hides passed checks until you press `a`. |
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
They cover startup with a temporary home directory, a lost connection and automatic reconnection.
The initial 1,000 CU grant does not appear as a balance on Home or Usage.
An engine test records the same amount and checks that the report identifies it as a recorded balance.
The Jobs test selects the second job at 88×22 and opens its details.
The same ID stays visible at 110×15 and 64×12.
The panel test opens Jobs and Usage from Home. It selects the second job and the second project.
The test checks both detail views and the return to Home without a daemon request.
At 88×22, the display test selects each of the 13 projects and checks its name and detail view.
Another test checks the loss of the service connection. System removes the current service readings.
The terminal test compares all four tabs at 88 columns and at 140 columns with `--width 88`.
It also checks that this limit has no effect at 80 columns.
The display tests check the column positions, the decimal points and the totals.
They also check long names, both sides of the hourly limit and the position of the stop time.

The 110×15 test starts demo 07 directly in a short terminal.
The test also checks that a hidden confirmation cannot send a stop request at 64×11.
At 64×12, the confirmation shows both job IDs and the controls.
The 108×26 test opens System with `2`. It checks the full list, audit details, all four pages and help.
A separate test used a temporary SQLite ledger and the release daemon with HTTP off.
It rejected three incorrect lists of lease IDs. The two selected leases stayed in `STOP_REQUESTED` without provider confirmation.
No test used a live Colab runtime.

## Terminal output time

The M3 Max ran the dashboard at 120×36. The times end at the pseudoterminal.
They exclude physical screen display time.

| Test | Trials | 95th percentile (ms) | Limit (ms) |
|---|---:|---:|---:|
| First demo frame | 100 | 10.332 | 50 |
| Tab change | 1,000 | 0.652 | 16 |
| Tab change during a 250 ms wait | 100 | 0.898 | 50 |
| Resize from 80×24 | 100 | 1.239 | 50 |

The first frame test used demo `07`. It excludes the time for a live service to reply.
All four measurements stayed well within their limits after the Orbit panel, arc gauge, and breathing-spacing updates.
The test socket held a refresh open for 250 ms. The tab changed before the reply in all 100 trials.
The fixed demo sent no bytes or daemon commands in 60 seconds.
An earlier run missed a resize immediately after launch.
The CLI now registers the resize handler before the first frame.
A separate test passed all 150 immediate size changes from 80×24 to 108×26.

The earlier short-window release passed 100 direct launches of demo 07 at 110×15.
The 95th percentile for the first frame was 3.866 ms after three warm-up runs.

## Reader test and visual pairs

Use the [release commands](README.md#quick-commands) to generate the gallery.
Open `target/gallery.html` locally. Select **Start the three-second test**.
Record the status and the next step after each screen disappears.
Four of five readers must give the correct response for each screen.

The pairs show the same conditions at 120×36. The new examples use event times that agree with the job status. The comparison hides the name and varies the position of each version.
The images show terminal cells from `1cd0851` and the current Rust build.
The new images omit empty rows below the last control.
The gallery includes 420 main views and 252 detail views across seven sizes and three themes.
The gallery opens on the Home page of screen 04.
Select screen 04 or 07 to compare Home, Jobs, Usage, System and all checks with the same data.
Select **Show details** on screen 03, 04, 07 or 09.

| Screen | View A | View B |
|---|---|---|
| Ready | [A](fixtures/tui/view-1a.png) | [B](fixtures/tui/view-1b.png) |
| Usage measurement (G11) | [A](fixtures/tui/view-2a.png) | [B](fixtures/tui/view-2b.png) |
| Stop request | [A](fixtures/tui/view-3a.png) | [B](fixtures/tui/view-3b.png) |
| Balance check | [A](fixtures/tui/view-4a.png) | [B](fixtures/tui/view-4b.png) |
| Offline | [A](fixtures/tui/view-5a.png) | [B](fixtures/tui/view-5b.png) |
