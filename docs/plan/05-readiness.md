# 5 · Dependency order, readiness and recovery

[Roadmap](../DEVELOPMENT_PLAN.md) · [CLI contract](cli.md) · [Next phase](06-isolation.md)

**Outcome.** An agent can start a lab, wait until its required services are usable and get a short explanation of any failure. The desktop shows the same dependency states and remaining claims.

## 5.1 Plan the graph before starting

- [ ] Add explicit service dependency edges, with conditions `started`, `ready` or `completed`. Keep nested recipe membership separate. Expand projects and groups, then resolve the transitive dependency graph against selected instances. Deduplicate shared nodes and retain edges for reverse stop. Use stable IDs to break ties.
- [ ] Default legacy services to launch acknowledgement. Require a probe for a `ready` edge and an explicit one-shot definition for `completed`. A successful one-shot exits zero. A long-running child exiting before readiness fails that step. Remote dependencies support only `ready` through an approved observation probe.
- [ ] Reject cycles with a path, missing definitions, untrusted executables, incompatible bindings and port conflicts before launch. Preview the exact graph and proposed acquisitions using `handy start --recipe ID --dry-run --json`. No receipt, process launch or reservation survives a preview.

## 5.2 Execute and observe

- [ ] Bind readiness results to the actual launch generation and report its resolved worktree revision or image digest/ID alongside probe evidence. A passing probe does not prove source or build provenance.
- [ ] Persist and enqueue the operation, then start eligible nodes in stable order. Keep unrelated operations responsive. Use short per-instance reservations for conflicting lifecycle changes and a bounded worker pool for independent probes. Do not hold the application mutex or a global lifecycle gate across network waits.
- [ ] Support TCP connect, HTTP(S) success and trusted local command probes. Default to a 30-second per-service deadline, 2-second attempt and 1-second retry interval. Default the server operation deadline to five minutes and clip attempts to the remaining budget. Bound response bodies and output.
- [ ] Record a join to an in-flight generation atomically in admission order. Releasing one activation cancels its pending claims and waits. Continue a shared probe while another activation needs that generation. Cancel it on final release, replacement or shutdown. A waiting client alone cannot seize ownership.
- [ ] Keep lifecycle and health separate. Report `unknown` before a probe, `healthy` after success and `unhealthy` on deadline or failed monitoring. Show waiting, ready, blocked and failed results, with cause and elapsed time. Continue monitoring configured services after startup. Ignore stale generations. Do not restart a failed service without a new explicit intent.
- [ ] Keep the CLI's plain `--wait` contract for operation completion. Add `--wait-for ready` to start and `handy wait --activation ID --for ready --timeout 60s --json` for a separate wait. Readiness checks cover required long-lived services and completed one-shots. Return `READINESS_UNDEFINED` for an unprobed required service. A client timeout ends observation only. A server deadline records a terminal result.

## 5.3 Handle failures and teardown

- [ ] A failed prerequisite blocks its descendants. Allow independent branches to finish. Return per-instance results and preserve claims for acquired resources. Leave partial successes inspectable until explicit release. Avoid claiming services that never started or stopping resources held by another activation.
- [ ] Release dependents before dependencies. Keep shared dependencies while another owner needs them. If cleanup fails, retain the outstanding claim and any still-required prerequisites. Do not rerun successful cleanup on retry. Make quit cancel pending starts and bound cleanup. Report incomplete actions as interrupted without replay on restart.
- [ ] Show the first failed dependency and blocked descendants in the desktop. Expose the same detail in operation results, with concise CLI failures and bounded log excerpts on demand. Include a recovery example that inspects, releases outstanding claims, corrects the binding and resubmits with a new key.

## 5.4 Optional integration verification

- [ ] Keep ordinary starts selective and fast: do not require full-stack launch, authentication, migrations or end-to-end tests. Offer a separate opt-in integration plan that inventories actual versions of UI, API, workers, gateway, identity and stores, including image or revision evidence. Check declared contract and migration compatibility; distinguish fresh data from migrated data and retain the previous revision and data for an explicitly tested rollback.
- [ ] Preview named disposable data, test identities, networks and ports and the expected effects before running. Estimate full-stack headroom including helpers and builds across CPU, memory, swap and PIDs using configurable host observations, not hardcoded laptop limits. Report insufficient or unknown capacity without silently expanding the start.
- [ ] For an approved scenario, perform a real authenticated sample read through the gateway as the intended test identity and verify the expected effect and an explicit refusal case. An open port or passing health probe is not application-level proof. Record sanitized actor, time, inputs, status and effect receipts, distinguishing agent, automation and personal actors and skipped, blocked and failed steps. Keep health, provenance and application test evidence separate.

## 5.5 Evidence

- [ ] Test a diamond graph with one shared DB, an independent worker, delayed HTTP readiness and a successful one-shot migration. Assert order by captured events and a controlled clock. Ensure a timeout blocks only affected descendants.
- [ ] Cover a cycle rejected before effects, an unprobed legacy service, one-shot failure, a probe superseded by restart, external dependency outage, release during a hung probe, a lost client and shutdown with partial work.
- [ ] Measure a warm selective start with verified cached images: assert no duplicate process, pull or build. Inject a stale listener and a missing gateway and verify neither is reported as a successful integration test. Record timings and the measured inputs.
- [ ] Run two activations sharing the graph. Release one during startup and verify exactly one underlying DB and no duplicate launch. Confirm final reverse stop and CLI/UI/MCP agreement. Pass the [merge gate](verification.md#merge-and-resume).
