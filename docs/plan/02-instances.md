# 2 · Service instances and the first CLI

[Roadmap](../DEVELOPMENT_PLAN.md) · [CLI contract](cli.md) · [Next phase](03-editing.md)

**Outcome.** A script can operate an existing recipe and retrieve a small, useful result. Two clients can share a service without confusing the definition, the running instance or the individual owners. Ship the three checkpoints in order.

## 2.1 Separate identity from execution

| Concept | Identity and lifetime |
| --- | --- |
| Service definition | Stable existing `commandId`. Names can change. A project owns definitions and a recipe selects them. |
| Lab | A named scope for instances and resources. Use the reserved default lab until phase 6. |
| Instance | Stable key from lab ID and service ID. Keep a deterministic default instance for each v1 command. Use an opaque, collision-free encoding of the pair. |
| Launch generation | Fresh value for each actual launch of an instance. Ignore late callbacks from older generations. |
| Activation | One accepted run's claims on instances. Distinct request keys can acquire the same running instance. |
| Operation | One durable action with its own request UUID, progress and result. A retry keeps the original action identity. |

- [ ] Replace command-only keys for runtime entries, child handles, warnings, frozen settings and cleanup. Tag logs, probes, exit callbacks and service results with instance and generation. Keep old receipt deserialization and the existing `commandId` fields.
- [ ] Make the default lab the explicit meaning of legacy requests. Preserve existing MCP default views and add opt-in scoped views. Update [React's runtime index](../../src/App.tsx), [selectors](../../src/lib/runtime.ts) and [types](../../src/types.ts) together. A command-only lookup must not pick a different lab.
- [ ] Introduce one immutable launch record per generation containing the resolved working directory, command, private environment and cleanup contract. Use it for managed start, status and stop. Persist sanitized metadata only. Reject incompatible acquisitions while the instance is in use.
- [ ] For a service without a managed launch, use the current configuration revision for observation. Ignore obsolete probes. Preserve explicit desktop cleanup of externally observed services with configured stop commands. Observation alone grants no control.
- [ ] Use fixture-only lab scopes to prove two instances can coexist before exposing lab creation. Show one launch for two owners of the same instance, separate handles and logs for two instances of one definition, and no effect from a delayed probe or exit after replacement.

## 2.2 Keep history usable

The v1 journal rewrites the complete operation collection on progress, includes it in snapshots and refuses new starts after 4,096 total entries. Reopening the app does not lower that count.

- [ ] Replace the lifetime count with a bounded active queue and a durable indexed receipt store. Use a local SQLite file for operations and activation claims only. Keep user configuration in versioned JSON. Use a single writer, atomic transactions, unique request and operation IDs, and indexed terminal-state and time queries. Include the SQLite library in desktop packaging and core tests.
- [ ] While holding the existing owner lock, import v1 receipts into a staged store in one transaction. Verify counts, lookup by both keys and prior results. Preserve each recorded session and intent, including the [legacy ambiguity rule](01-runtime.md#13-close-retry-and-reconciliation-gaps). Mark unfinished operations interrupted and clear live authority.
- [ ] Keep a verified private copy of the original journal. Publish the validated database and replace the old journal path atomically with a migration marker that the v1 reader rejects. Start accepting effects only after both are durable. If interrupted before the marker, revalidate against the current source and rebuild the stage if needed. After the marker, require the matching database. Test both interruptions, missing storage, repeated opens and downgrade refusal. Document recovery and update the README.
- [ ] Keep exact receipt lookup across restart. Do not evict retry keys or silently reuse them. Keep terminal history on disk and expose pages of 50 by default, at most 200. Show current acquisitions, pending cleanup and nonterminal operations independently of recent history. Keep the last 12 results in the desktop activity panel.
- [ ] Preserve the default legacy MCP view, including full operation history. Offer a compact snapshot and paged history explicitly. Use them for the UI and CLI. Build filtered responses without constructing a full journal snapshot. If the legacy result exceeds the transport budget, return a structured size error directing clients to the paged view. Never silently truncate.
- [ ] Bound outstanding start requests at 4,096. Dispatch from durable receipts through bounded workers. Reserve release admission independently of starts and preserve ordering for conflicting actions. Reject unrecordable actions explicitly on storage failure. Keep the phase 1 release tests and move the lifetime-limit assertion to migration coverage.

**Proof.** Upgrade a v1 fixture containing more than 4,096 receipts, open it twice, submit a fresh start and release, then retrieve the oldest original result. Test conflict, interrupted import, corrupt input, failed writes, concurrent identical requests and cleanup under queue pressure. Verify that the size of a routine health response does not scale with completed history. Document on-disk growth and backup/restore, including the risk of using an older binary with stale receipts.

## 2.3 Deliver the scriptable client

- [ ] Implement the [phase 2 CLI surface](cli.md#phase-2-command-surface) using the existing Rust MCP client and local endpoint. Provide compact server projections, structured errors, bounded waits and native help. Keep the existing bridge behavior.
- [ ] Show the desktop access setting as **Local automation** and explain that it enables both CLI and MCP. Keep enable, disable and rotate. Update accessibility selectors in the Linux harness with the UI. Preserve server-assigned session attribution for both clients.
- [ ] Add a short agent guide with shell and programmatic examples, command discovery, nonzero exits, safe retry and minimal-output recipes. Include a repo-local agent skill that points to the guide. Keep setup opt-in and verify examples against the shipped executable.
- [ ] Run the actual CLI against a temporary desktop endpoint in core integration tests. Extend the package scenario with a CLI acquisition alongside the UI and an independent MCP client. Check all three see the same owners, logs and final release. Compare output bytes using the [measurement procedure](cli.md#verification).

**Exit.** Pass the [merge gate](verification.md#merge-and-resume) and document any split PRs in the tracker. Introducing persisted instance definitions and editing belongs to phase 3.
