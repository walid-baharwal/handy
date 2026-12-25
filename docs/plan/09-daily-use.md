# Phase 9 · Daily use at scale

Decision plan for 25 December 2026. Baseline is main `404162e`. Checked items have supporting local evidence. Partially verified items remain open until the remaining checks pass.

## Local evidence and remaining checks

- The [workspace report](../evidence/phase-9-workspace/README.md) records the original measurements, current layout, timing tradeoffs and fixture screenshots. Six Chromium fixtures passed on a production build. They use synthetic IPC. Browser checks cover the listed flows and sizes, with no exhaustive claim about every component state, native platform or input combination.
- The first extracted Fedora RPM passed 18 native checks in disposable profiles. These included creating, filtering and inspecting a 32-service stack, returning focus after Escape, opening Logs, shared ownership across desktop, CLI and MCP, portable import, credential renewal and revocation. Close with and without a tray host, reopening and explicit Quit passed separately. The daily profile was left untouched.
- A disposable Docker pilot covered an existing Compose service and a separate live test covered gateway access, peers and retained data. The crash and mixed-source suites use a Docker protocol fixture. The swap suite exercises real loopback HTTP responses, including 503. These are distinct checks. A production registry, live client lab and a single all-real mixed deployment remain outside this evidence.
- Windows now checks the owner and access list on the opened file or directory. This avoids PowerShell provider path handling and per-read process startup. A new Windows test exercises spaced Unicode paths, inherited permissions, concurrent readers and rejection of an extra reader. The Windows API calls were type-checked locally. Confirmation of the original launch and access failures requires a Windows runner.
- Before shipping, run the integrated suites and package probes, review all four hosted jobs on the merged revision and verify the installed launcher's permissions and reopen behavior. Keep user sessions undisturbed until the handoff.

## What should get easier

A developer opens Handy, finds one API among 32 services, sees which version is running and who depends on it, tests another image, diagnoses a failed readiness check and returns to the previous image. An agent can do the same thing using stable IDs. Neither operator should need to remember which work belongs to the other. Shared definitions, per-environment runs and resources, and externally managed services must remain distinguishable throughout.

Keep the paper grid, solid panels, ink borders, lime selection, serif titles and monospace details. Improve information hierarchy, interaction and reliability without changing the brand. Keep the existing desktop runtime, ownership ledger and local CLI/MCP transport.

## Evidence behind the order

- The [baseline workflow](https://github.com/walid-baharwal/handy/actions/runs/50614637931) passed Ubuntu and both macOS jobs. Windows failed 14 checks reporting an automation directory privacy error and one launcher test. Investigate the cause before changing either permissions or tests.
- In an isolated Chromium fixture with 32 services and 12 activations, the Stacks page mounted 214 buttons including collapsed controls. One service Logs action fit at 880 × 600. Expanding activity moved Console output from y=377 to y=1385. Stacks scrolled to y=950 returned at y=20 after visiting Recipes. The main area already has a scrollbar.
- Source review found that starting and stopping can count as running in aggregate, status and health are separated across views, and a filtered Console can immediately clear the entire lab. A dialog can discard an edited draft on backdrop press. Changing a folder can leave earlier suggestions visible.
- A configured external stop command can run on an observed service. Generated Compose commands can affect a whole project. Existing shared activations protect known Handy generations. They do not establish ownership of detached dependencies.

## Delivery order

Start tracks A, B and C together. Agree on the service state examples before connecting B to D. E depends on D. F runs throughout and closes the phase. Each owner first captures a failing regression or measured baseline. Keep changes in local commits and integrate the reviewed batch once.

### A · Stabilize the release and measure it

- [ ] Reproduce the Windows directory and second-launch failures in their actual temporary profile locations. Verify ownership, inherited access, Unicode paths, spaces, parallel startup and stale records. Correct the root cause while continuing to reject untrusted files. Do not relax access controls or skip tests.
- [ ] Run the existing shell, editor, resource and log browser fixtures in CI against one built frontend. Pin the browser setup, wait for server readiness and collect redacted failure captures. Include the Linux tray and no-tray reopen cases with the packaged checks. Reuse existing builds.
- [ ] Record cold and warm launch, time to usable service list, search-to-paint, tab changes, memory and CPU during idle and streaming. Use the same machine and fixture for comparisons. Check 32 and 100 services, 12 concurrent activations, 5,000 log entries and sustained output to the retention boundary. Profile before changing the 2-second reconciliation or introducing more virtualization.

### B · Make the daily workspace efficient

- [ ] Keep Run environment separate from navigation. Show the active environment, number running, issues and active agent access in a compact area. Open Automation and Runtime activity in independently scrollable panels. Keep critical errors visible even when panels are closed. Preserve keyboard access and focus return.
- [x] Add search across saved stacks and services, filters for project, health and ownership, and collapsible groups. Recipes should be searchable by name and included service. Show active filters and one clear reset. Search filters visibility only. A group action must state its complete scope even when some members are hidden.
- [ ] Show name, state, readiness, ownership and a short revision when known. Keep Logs and the appropriate primary action visible. Move occasional actions into an accessible menu and show the full path, source, dependencies, effective limits, owners and last failure in details. Expose the reason for blocked actions without relying on hover. Reuse the agent catalog's classification.
- [x] Remember filters, expanded groups, scroll anchor and keyboard focus per environment and view. Back from a service's logs returns to that row. If the row disappeared, focus a nearby row or the list heading. Never restore an action against a different lab.
- [x] Verify at 880 × 600, 1180 × 760 and 1440 × 900, increased text size, keyboard only and reduced motion. At minimum size with activity closed, expose at least three service rows and their primary actions. Opening activity must not move the Console down the page. All controls must be reachable with no page-wide sideways scroll.

### C · Give every interaction a clear outcome

- [ ] Apply shared rules to buttons, menus, dropdowns, fields, toggles, tables, tabs, dialogs, notices, tooltips, scroll areas and empty states. Verify default, hover, pressed, focus, selected, disabled, loading, stale, failed and success states. Use solid surfaces over the grid, visible scroll affordances for overflow, distinct focus, readable labels and text plus icons for meaning. Test long paths, translated-length labels and unbroken IDs. Avoid hover-only actions and invisible text during transitions.
- [x] Keep form actions reachable in short windows. Escape, close and backdrop dismissal preserve dirty edits or offer a discard choice. Clear folder suggestions immediately on path changes. Reject out-of-order detection results. Show validation, retry and saved state inside the active editor. Use Stack and Recipe consistently in visible copy.
- [x] When creating a stack or recipe, show existing matches before duplication, allow deliberate alternatives and explain shared versus local edits. A new profile should guide users through selecting a folder, reviewing services, running one, opening logs and releasing their own run.
- [x] Keep Console paging, anchored history and live follow. Show when following is paused and when history expired. Distinguish loaded matches from total retained output. Confirm lab-wide clear with lab name and scope even when filtered. Test copy failure, clipboard feedback, long lines, resize, unavailable logs and clear during a page read.
- [ ] Apply the same checks to Versions, Bindings, Resources, local inputs, readiness, transfer, integration, permissions and cleanup. A stale preview provides a refresh path without losing safe edits. Show measurement age and unknown capacity. Do not present missing telemetry as zero.

### D · Make lifecycle state trustworthy

- [ ] Agree on shared examples for pending, starting, running but waiting, ready, unhealthy, stopping, stopped, interrupted, unknown and cleanup required. Keep execution, readiness and ownership separate. A recipe with all members starting must not say Running. A partial failure identifies the blocking dependency and offers its logs and a safe next step.
- [ ] Show pending work at the affected row immediately. Guard duplicate clicks and retries with the existing request IDs. Preserve the original operation on uncertain delivery. Do not automatically retry an effect after a restart.
- [x] Distinguish Release my run, Stop managed service, and external controls. Show who remains and what will stop. Never infer ownership from a name, PID, port, probe result or image alone. Preserve intentionally configured external operations behind clearly scoped review. Apply the same rules to agents.
- [ ] Pilot a disposable RabbitMQ-style service with one exact Compose project and service. Keep the existing bridge responsible for external resources. An unavailable daemon or ambiguous status is unknown and must not trigger a start. Test pre-running, initially stopped, two concurrent recipes, unrelated peers, restart and volume marker. Only stop an exact instance this run is authorized to stop. No project-wide down and no automatic volume deletion. Do not alter real Kainam resources.

### E · Recover interrupted work and verify swaps

- [ ] Interrupt a disposable desktop during launch, immediately after Docker returns an ID, during a switch and during cleanup. On two subsequent opens, reconcile records against exact verified identities. Present unresolved work for review. No duplicate launch, silent adoption, loss of data or automatic replay. Expose equivalent findings via CLI.
- [x] Distinguish replacement launched from replacement ready. For services with a readiness policy, support a bounded wait and explicit restore choice. Exercise delayed success, a live API returning 503, failed restore and a service without a probe. Preserve port, peer connectivity, unrelated identities and a database marker. State that restoring an image does not restore database contents.
- [x] Run a full portable recipe in a fresh isolated profile with a process, local and published image fixtures, an approved build and an external dependency. Verify required local bindings, no secret export, no implicit launch, independent labs, a single-service swap and baseline export while an override is active.

### F · Release decision

For each change record the reproduction, unchanged passing assertion, scope and remaining limitations. Fix a test only when evidence shows its premise or tooling was wrong. Retain the original user outcome. Keep the [verification guide](verification.md) as the execution reference.

Ship when the baseline failures are resolved, the 32-service journey passes by keyboard and pointer in the installed Fedora package, supported CLI actions produce matching outcomes, and recovery and ownership tests protect other runs. Verify the merged build on main across supported platforms. Keep deliberate permission choices through update and test Close, launcher reopen and Quit separately. Report skipped or unavailable coverage explicitly.

Defer new dashboards, a new theme, a separate orchestration daemon and automatic adoption of running containers. Reconsider only if the measured workflows still cannot be completed.
