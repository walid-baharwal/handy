# 1 · Stabilize the shared runtime

[Roadmap](../DEVELOPMENT_PLAN.md) · [Verification](verification.md) · [Next phase](02-instances.md)

**Outcome.** Ship the existing desktop and MCP feature with reliable ownership, bounded responses and recoverable operations. Keep the ten current tool names, request shapes, v1 configuration and tray behavior. No new CLI commands in this PR.

## 1.1 Reproduce the failures

- [ ] In [core_tests.rs](../../src-tauri/src/core_tests.rs), reproduce the missing `db.starts` marker under load. Use the existing bounded `wait_started` before checking the count. Keep the exactly-once assertion and check again after release. Launch acknowledgement alone does not guarantee the fixture wrote its file.
- [ ] Set a synthetic sensitive environment value to `api` in the fixture. An MCP snapshot currently changes the service ID to `[redacted]` while the UI and map key still use `api`. Test a short value that overlaps a status or UUID and a log line containing the synthetic secret.
- [ ] Exercise a v1 command ID of 380 ASCII characters with a 1,024-byte page and a long message. The current truncation loop can keep appending its marker without shrinking. Test the sizing helper with a bounded iteration count or isolate it in a process with a timeout so a failure cannot stall CI.
- [ ] Add deterministic fixtures for the repair cases below. Reproduce the suspected failures first. Record evidence if the current code already handles a case.

## 1.2 Make acquisition and cleanup precise

Work in [application.rs](../../src-tauri/src/application.rs) and [runtime.rs](../../src-tauri/src/runtime.rs). Keep the requested service list on the operation. Maintain the activation's actual acquisitions separately.

- [ ] A queued start reserves intent. It acquires each service when that step succeeds. Preserve outstanding launch-derived cleanup duties even if startup fails. A failed spawn with no acquired resource holds nothing. A future queued start cannot change an earlier release decision.
- [ ] On release, remove each successfully released claim, including a shared claim retained by someone else. Keep only unresolved claims for retry. Distinguish an observer of an external service from authority to stop it. Respect the existing explicit desktop cleanup path.
- [ ] Track live child control and pending configured cleanup separately. Capture the cleanup settings at launch. Wait for a terminal child acknowledgement before reporting stopped. A child exit or status observation must not erase a failed cleanup. Retry only outstanding work with a fresh request key. An identical key returns the previous failure.
- [ ] Keep the UI activation panel and MCP responses consistent. Show the services still held, failed outcomes and retryable cleanup. A completely failed launch with nothing acquired must not block editing or require a release.

**Proof.** A starts API and DB, B shares DB, API cleanup fails while its child exits. A retains only the failed cleanup. B's release stops DB. Retrying A cleans up API once. Also test a failed start followed by a different owner successfully starting and releasing that service, and a stop queued before a later start.

## 1.3 Close retry and reconciliation gaps

- [ ] Normalize UUIDs and validate the original action, target or activation, and expected session in one admission transaction. Resolve desktop target stops under that same lock. Keep original target intent separate from the selected activation. A retry after another acquisition must return the first receipt. A different target or action must give `IDEMPOTENCY_CONFLICT`.
- [ ] Persist a versioned record of the original intent on new receipts. Some legacy desktop stops record only the chosen activation. Preserve lookup, return a conflict for an ambiguous retry and perform no new release.
- [ ] Reserve worker capacity before durable acceptance or record a terminal interruption if dispatch fails. Reject a pre-replacement write failure without effects. On a post-rename sync error, reconcile the on-disk record under the owner lock before admitting more work. If durability remains uncertain, report it with the original key. Keep live progress distinct from the last durable checkpoint.
- [ ] Preserve request IDs on uncertain delivery in [api.ts](../../src/api.ts). Query the original receipt before attempting recovery. Do not auto-replay on restart.
- [ ] Capture a coherent runtime view and revision. Publish state changes with their revision and invalidate obsolete probe results after edits, deletion or reuse of an ID. Keep slow status checks outside the configuration lock. Race a delayed check against an edit in a test.
- [ ] Preserve the existing 4,096-receipt admission rule for this checkpoint. At capacity, prove stop/release and exact retries still work over UI and MCP. Reopen the profile, retry both releases with the original session and keys, and reject new work against the old session. [Phase 2](02-instances.md#22-keep-history-usable) removes the lifetime lockout.

## 1.4 Bound output and protect machine fields

- [ ] Replace recursive whole-response substitutions in [mcp.rs](../../src-tauri/src/mcp.rs) and [security.rs](../../src-tauri/src/security.rs) with explicit agent projections. Keep status enums, cursors and protocol UUIDs intact. Withhold legacy shell text and raw environment values.
- [ ] Declare application-generated UUIDs and simple legacy identifiers public routing fields. A coincidental value match such as `api` must not break lookup. For legacy IDs with credential syntax or embedded control characters, refuse automation exposure with a sanitized desktop repair message. Use one policy for map keys, references, operations, logs and errors. Generate opaque UUIDs for new definitions.
- [ ] Redact free text before storage or exposure, including error messages, log text and startup warnings. Avoid a second transformation after sizing. Correct tool descriptions and annotations for user-defined start/stop commands. A configured cleanup script can have destructive side effects.
- [ ] Truncate from the original text on UTF-8 boundaries, append at most one marker and cap the search. Measure final serialized page JSON including escaping, cursor and metadata. Return `LOG_BUDGET_TOO_SMALL` if even a marker cannot fit. A nonterminal successful page advances the cursor. Preserve clearing, eviction and restart signals.
- [ ] Check the real MCP envelope separately because the SDK can include text and structured results. Test escaped strings, long IDs, empty pages, minimum and maximum budgets, filtered pages and repeated reads. Avoid blocking other log writers during large reads.

## 1.5 Merge gate

- [ ] Recheck single-owner locking, same-user IPC, disabled-on-restart access, rotation and revocation. Confirm no second runtime opens when the desktop is absent. Check v1 load/save and backup recovery against existing profiles copied into temporary directories.
- [ ] Run the [common checks and Linux package scenario](verification.md). Recheck the repaired test with normal concurrent execution. Preserve the original smoke evidence and date new evidence separately.
- [ ] Update the MCP guide for actual behavior, remaining limits and test results. Review the complete feature diff against current remote `main`, open the phase 1 PR and verify its merge before moving to phase 2.
