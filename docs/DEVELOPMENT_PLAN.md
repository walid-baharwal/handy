# Handy development plan

**Start here.** This is the implementation roadmap for the desktop app, CLI and MCP integration. It replaces the delivery order in the [original proposal](mcp-architecture-proposal.md). The [existing MCP guide](mcp-phase-one.md) describes the November build. The [agent guide](agent-guide.md) describes the available local automation commands.

**Next action** · Finish [Phase 9 · Daily use at scale](plan/09-daily-use.md) by checking the integrated release and hosted Windows job. See [measured workspace results](evidence/phase-9-workspace/README.md). For current desktop and automation workflows, start at the [documentation index](README.md). Follow the [verification guide](plan/verification.md) for changes and the [Fedora backup instructions](../README.md#backups-and-upgrading) before upgrading.

## What we are building

A developer can start a recipe in the desktop app. A coding agent can start a second recipe from the terminal, inspect failures and release its own run. Both see the same services. If they share a database, Handy starts it once and stops it after the last owner releases it. Changing one API's worktree leaves the worker, database and other labs alone.

The last acceptance test runs a mixed-source lab with two Git worktrees, published and local immutable images, an explicitly approved local build and a remote dependency. It snapshots and safely restores selected versions, then transfers the recipe to a fresh profile without credentials or machine paths.

## Roadmap and progress

Use the row for the current phase and its linked checklist. The phase numbers below apply throughout this plan. The original three stages map to 1, 2–4 and 5–7.

| Phase | Deliverable | Starting point | Default branch |
| --- | --- | --- | --- |
| [1 · Shared runtime](plan/01-runtime.md) | Correct releases, retries, snapshots and bounded logs. Merge the existing MCP work. | Merged in PR #7; initial Fedora package smoke passed | `main` |
| [2 · Service instances and CLI](plan/02-instances.md) | Stable instance identity, sustainable receipt history and a compact [agent CLI](plan/cli.md) | Merged in PR #8; Fedora package smoke passed | `main` |
| [3 · Recipe editing](plan/03-editing.md) | Preview and apply validated definitions from the UI, CLI or MCP | Initial editing merged in PR #9; CI tracked separately | `main` |
| [4 · Execution bindings](plan/04-bindings.md) | Switch one worktree, resolve immutable images, approve exact local builds and inspect approved remote dependencies | Mixed-lab switching and restore fixes merged in PRs #41 and #54. Real-engine verification remains open. | `main` |
| [5 · Dependency readiness](plan/05-readiness.md) | Start in dependency order, wait with deadlines and recover from partial failure | Graph, monitoring and one-shot increments merged; real-stack evidence outstanding | `main` |
| [6 · Isolated labs](plan/06-isolation.md) | Run independent labs with scoped snapshots, restore and explicit cleanup | Initial isolation, resource controls and exact-container cleanup merged; volume/project-wide cleanup remains constrained | `main` |
| [7 · Portability](plan/07-portability.md) | Export, preview and import recipes. Demonstrate the packaged workflow end to end. | Import/export and a simple packaged transfer to a fresh profile passed; the full mixed-source transfer remains open. | `main` |
| [8 · Resources and connected labs](plan/08-resources.md) | Budget a connected lab, swap one service, restore it and share the reviewed baseline | Resources and connected workflows merged; local Fedora and synthetic real-engine checks passed. Broader platform and full transfer evidence remain open. | `main` |
| [9 · Daily use at scale](plan/09-daily-use.md) | Reliable ownership, recovery, fast navigation and consistent interactions across the desktop and agent workflows | Implemented locally with browser and disposable Fedora checks. Hosted matrix and installed profile checks pending. | `main` |

## Baseline verified on 19 December 2026

- The personal repository is `walid-baharwal/handy`. Local feature tip `8f3f9fd` contains the desktop runtime, ten MCP tools and the [Linux smoke report](packaged-mcp-smoke.md). The remote had no feature branch or matching PR. [PR #6](https://github.com/walid-baharwal/handy/pull/6) covered the platform foundation.
- Remote `main` was `abbe413`. Its tree matched the feature base `5e420b5`. There was no code to bring in from that merge. Check again before publishing. The local `main` branch lagged its remote.
- The production frontend build, four frontend tests and three portable Rust tests passed. The first core run passed 30/31. The shared-recipe test read its launch marker too early. It passed alone and the second full run passed 31/31. A separate synthetic environment test reproduced an MCP identifier mismatch.
- The saved RPM hash matched the November report. The December review did not repeat native desktop or package testing. Rust formatting, GTK/WebKit/D-Bus development files, Xvfb and xdotool need restoring on this host. Treat the recorded November success as historical evidence.

## Decisions that span phases

| Decision | Practical consequence |
| --- | --- |
| The tray app owns the runtime | Tauri and authenticated local requests go through `HandyApplication`. Only it writes configuration, tracks operations and controls services. A missing desktop produces a clear error. |
| CLI first for automation | Let scripts and agent hosts compose commands, select fields and filter logs. Keep `handy mcp` for clients that use MCP. Reuse its authenticated IPC and Rust client. Do not add a daemon, HTTP listener, scripting engine or model dependency. |
| Keep ownership explicit | A request identifies one intent. An operation records progress. An activation holds acquired instances. An instance identifies one runnable service in a lab. A generation identifies one launch. A PID, port or connection alone confers no ownership. |
| Use a shared local trust boundary | Authenticated automation clients can explicitly release a known activation across reconnects. Clients should keep and release their own IDs. Session attribution does not enforce per-agent permissions. Definition edits require separate opt-in. |
| Make state recoverable | Persist acceptance before effects. Exact retries return the prior result. Reconnect reads current state. Restart interrupts unfinished work without replay. Keep old configuration, backups and prior receipts readable through upgrades. |
| Keep local data local | Store roots, credentials and machine-specific bindings outside portable recipes. Resolve references per execution. Use synthetic fixtures for testing. Keep organization-specific commands in lab definitions. |
| Make changes visible | Each phase ships the relevant desktop controls, CLI help, structured responses, tests and usage docs together. Keep lifecycle, readiness, active owners and pending cleanup distinct. |

**Storage.** Phase 2 uses embedded SQLite for operation history; configuration and portable recipes remain JSON. No database server is required. See the [backup and migration guidance](../README.md#backups-and-upgrading).

## How to run the work

After the user starts implementation, continue from the first incomplete item through the roadmap. No routine switch back to planning is needed. The plan describes delivery defaults. The user's current instructions govern the run.

1. **Resume from evidence.** Read this page, the active checklist and the [verification guide](plan/verification.md). Check the origin, branch, working tree, current remote tips, open PRs and last CI result. Reconcile the tracker with Git before starting. Preserve unrelated work and existing checkpoints.
2. **Delegate development.** The coordinator writes the plan and supervises. Sol and Terra workers at medium effort implement, write regression cases and review changes. Assign one PR lead and one dedicated main CI fixer.
3. **Keep changes independent.** Agree on shared types before parallel work. Assign each file or shared section to a single writer. Workers report their handoff, evidence and unresolved risks to the PR lead.
4. **Validate locally, then ship once.** Reproduce failures locally, make focused local commits and rerun affected cases. Before publication run the complete candidate through the local checks and packaged scenarios. Hold publication for unresolved defects or blocked required scenarios. Once green, push all commits together and use one PR. Keep required protections. Use hosted CI for platform coverage unavailable on the development machine.
5. **Record progress as you go.** Tick a task only when its proof exists. Update the row, next action and handoff below at each tested checkpoint. Include the preceding merge SHA in the next checkpoint, or in the final handoff after the last merge. Do not create an extra PR just to record its own SHA.
6. **Handle interruptions.** Fix reproducible failures and retry transient checks. If credentials, a product decision or a destructive action outside the plan blocks progress, record the exact blocker and continue independent work. Leave a precise resume point. Never claim a merge, release or test without evidence.

## Current handoff

| Field | Value |
| --- | --- |
| Last locally verified production merge | `7eb556f` — Fedora package passed 12 desktop smoke checks; separate tray/no-tray close scenarios also passed. |
| Active work | Audit the current user and agent guides against the installed user-local Fedora build and monitor hosted platform checks. |
| Next proof | Confirm hosted CI for current main and the remaining end-to-end and platform gaps; keep fixture evidence distinct from production validation. |
| PR / CI / merge | [PR #7](https://github.com/walid-baharwal/handy/pull/7) merged `72ec2bf`; [PR #8](https://github.com/walid-baharwal/handy/pull/8) merged `74919f6`; [PR #9](https://github.com/walid-baharwal/handy/pull/9) merged `2186892`; [PR #11](https://github.com/walid-baharwal/handy/pull/11) merged `a301d0b`; [PR #13](https://github.com/walid-baharwal/handy/pull/13) merged `3bf4390`; [PR #15](https://github.com/walid-baharwal/handy/pull/15) merged `eeb7d0e`. [PR #18](https://github.com/walid-baharwal/handy/pull/18) merged `5942ce1`. [PR #19](https://github.com/walid-baharwal/handy/pull/19) merged `3e12940`. [PR #21](https://github.com/walid-baharwal/handy/pull/21) merged `fc4701e`; [PR #23](https://github.com/walid-baharwal/handy/pull/23) merged `0fd1b6e`; [PR #25](https://github.com/walid-baharwal/handy/pull/25) merged `b87fb8c`; [PR #26](https://github.com/walid-baharwal/handy/pull/26) merged `8da029a`; [PR #27](https://github.com/walid-baharwal/handy/pull/27) merged `d31f0d9`; subsequent cleanup, integration and acceptance increments through [PR #39](https://github.com/walid-baharwal/handy/pull/39) reached main. These increments were merged while CI was running at the user’s request. |
| Environment | Fedora 45 local package smoke passed on `7eb556f`; a strict local Docker 29.10.2 fixture also exercised scoped gateway switch and restore on an earlier candidate. The fixture used a synthetic HTTP secret peer. Hosted CI for newer main remains pending; do not infer success from merge. |

**Current risk handoff.** [PR #52](https://github.com/walid-baharwal/handy/pull/52), [PR #53](https://github.com/walid-baharwal/handy/pull/53) and [PR #54](https://github.com/walid-baharwal/handy/pull/54) addressed worktree, listener ownership, build recovery and shutdown findings. Linux listener ownership and gateway relay checks depend on host capabilities and fail closed where unavailable. The local synthetic Docker scenario is not evidence of a real Secrets Manager SDK integration, a live imported-profile roundtrip, or every engine configuration. Warm-cache timing and the full packaged mixed-source scenario remain open. Check the exact artifact and CI run before use.

**Finish line.** Record what passed and what remains unverified across all eight phases. Link the tested revisions, local evidence, PR and resulting merge. Signing, auto-update distribution, release publication, connecting a real agent account and changes to cloud infrastructure are separate work.

## UI continuity

Preserve Handy’s existing theme, styling, colors, typography, spacing, icons, controls, layout and visual character throughout the roadmap. Phase 1 UI changes should improve the legibility of ownership, cleanup, retry and pending states without a redesign.
