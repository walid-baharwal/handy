# Phase 9 workspace checks

Measured 25 December 2026 with synthetic desktop IPC, 12 active claims and Chrome 157 on Linux. The same machine loaded archived production assets before and after the workspace change. [The workspace fixture](../../../tests/workspace-browser.cjs) opens a fresh page, waits for the stack and two animation frames, then repeats that navigation. Cold and warm refer to these first and second page loads. Native launch time and Docker startup are outside this measurement.

| Window | Services | Full rows before → after | Mounted main buttons before → after | Cold ms | Warm ms | Search ms | Stacks to Recipes ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 880 × 600 | 32 | 1 → 4 | 214 → 102 | 411 → 441 | 207 → 210 | 110 | 127 → 130 |
| 880 × 600 | 100 | 1 → 4 | 622 → 306 | 369 → 370 | 244 → 243 | 112 | 97 → 168 |
| 1180 × 760 | 100 | 4 → 7 | 622 → 306 | 382 → 401 | 277 → 260 | 101 | 128 → 159 |
| 1440 × 900 | 32 | 6 → 10 | 214 → 102 | 286 → 309 | 194 → 193 | 116 | 122 → 97 |

Search measures entry of the final service name until one matching row and two animation frames. It was unavailable before this change. Each timing is a single observation with browser automation overhead and concurrent work on the host. This first build rendered all recipe services on entry. The 100-service tab change took longer in both window sizes. These samples do not establish an overall speedup.

At 880 × 600, expanding activity previously moved Console from y=377 to y=1385. It now stays at y=350. Returning from Recipes to Stacks restored the 950 px position at every size. Previously the view returned to 0 or 20 px. All four cases showed zero horizontal overflow on the main pane. The checks also cover larger text, reduced motion, ownership filters, a shared run review, full action scope under search, per-lab state and keyboard return from Logs.

[Before](before-stacks-880-100.png) · [After](stacks-880-100.png) · [Service details](detail-880-100.png)

## Follow-up on switching to Recipes

Profiling isolated the cost of mounting 100 service rows and 300 controls immediately. Recipes with more than 24 services now open as a summary with their full count. Search and filters reveal matching rows. Manual expansion persists separately for the filtered and unfiltered views in each lab. Stacks stay expanded by default.

With the same 100-service fixture, we alternated between the original, fully expanded and summary builds in Chromium. We discarded two warm-ups and measured nine switches per build at each size. Timing started at the in-page Recipes button click and ended after two animation frames. This excludes the external automation overhead included in the first table.

| Window | Original median | Expanded median | Summary median |
| --- | ---: | ---: | ---: |
| 880 × 600 | 32 ms | 67 ms | 33 ms |
| 1180 × 760 | 33 ms | 67 ms | 33 ms |

At both window sizes the sum of median renderer layout and style recalculation times fell from 26 ms to 4 ms for the summary view. The browser regression checks default summary size, complete Run scope, service search, keyboard expansion and preservation of all 100 manually expanded rows across navigation. The timing observations are diagnostic and are not CI thresholds.

## Recovery and image changes

[The review fixture](../../../tests/recovery-browser.cjs) uses 100 expanded services at 880 × 600. Tab and Enter opened details on the last row after scrolling more than 3,000 px. Escape restored focus to More. It checked all nine startup observations and the separation between status and next step. The local process review required explicit confirmation, disabled clearing when the switch was turned off and submitted only the selected resource, lab and session. Cleanup retained the example database volume by default. Cancelling a durable-data preview sent no mutation. The next non-durable confirmation sent the expected preview ID, lab ID, session ID and durable confirmation flag.

The image review showed the current and replacement identities, lab, service, peers, DNS alias, readiness timeout, limits and the warning about database contents. Keyboard confirmation sent separate switch and restore requests with the expected preview IDs. These assertions cover the UI and IPC request shape. All responses came from the fixture. No Docker services, user settings or real volumes were touched.

[Recovery](recovery.png) · [Cleanup review](cleanup.png) · [Image review](version-switch.png) · [Replacement scope](version-scope.png)

## Console measurements

[The log component fixture](../../../tests/log-viewport-browser.cjs) sampled Chromium renderer main-thread task time divided by elapsed time and the used JavaScript heap in an 880 × 600 viewport with over 5,000 log entries. One idle second rounded to 0% busy and 21 MiB used. During 20 batches of 100 lines with 50 ms pauses, it measured 25% busy and 6 MiB used at the end. Garbage collection changes the heap sample. The measurements exclude whole-system CPU and process memory. Fewer than 90 log rows remained mounted and the viewport stayed within 24 px of the latest output.

## Repeat

Run `pnpm build` and `pnpm test:browser` with the configured Chromium installation. To compare two archived frontend builds, run `node tests/workspace-browser.cjs` separately with `HANDY_BASELINE_DIST` pointing to the earlier built directory and `HANDY_AFTER_DIST` pointing to the later one. Set only one variable per run. Set `HANDY_BROWSER_SCREENSHOTS` to an empty output directory for captures. The baseline records measurements without requiring features introduced later.
