# CLI contract for coding agents

[Roadmap](../DEVELOPMENT_PLAN.md) · [Phase 2](02-instances.md) · [Verification](verification.md)

The [agent guide](../agent-guide.md) covers the installed CLI, local automation controls and current examples. Use offline help from the installed executable to check that build’s command surface.

## Process and access model

An agent host can run a script that calls Handy, checks exit codes and returns just the failures to the model. Programmatic tool calling runs in the agent host. It requires access to a local command runner or a compatible connected tool. Handy has no model runtime or code evaluation endpoint.

1. Parse native arguments in [main.rs](../../src-tauri/src/main.rs) before GUI setup. Preserve desktop launches, platform launch arguments and `handy mcp [--connection PATH]`. Unknown CLI commands exit with usage. Help and version work offline.
2. For typed commands use the same [authenticated connection](../../src-tauri/src/ipc.rs) as the bridge. Create an in-process Rust MCP client as demonstrated in [core tests](../../src-tauri/src/core_tests.rs). Consume structured results and check protocol and tool errors. Keep the application store and process manager inside the desktop.
3. Discover the connection using the existing app data directory or explicit `--connection PATH`. The desktop displays the path under **Automation settings**. Read the token from its protected file. Never print the token or accept it as an argument. Respect disabled access, rotation and revocation. A CLI command must not enable access or launch the desktop.
4. Use server-issued automation session IDs for attribution. Display these in the UI as local automation alongside desktop actions. A client-supplied name is only a display hint. Opening and closing a CLI process changes no activation ownership.
5. Keep existing MCP tools callable with their original parameters. Add optional filters and compact response modes to the tools that need them. Add focused tools for later operations. Replace hard-coded tool counts in tests with required-name and schema checks when the catalog expands.

## Discovery, lifecycle and logs

| Command | Behavior |
| --- | --- |
| `handy --help`, `handy <command> --help`, `handy --version` | Discover commands, examples, limits, exit codes and required access. |
| `handy status --json` | Return session, revision, config revision, service counts by lifecycle and health, and active acquisition count. No command text, history or logs. |
| `handy projects list`, `handy recipes list` | Return stable IDs and names. Resolve a recipe through the application when membership is requested. |
| `handy labs list`, `handy labs inspect --lab ID --resources` | List lab identities and optionally show a selected lab’s recorded resource summary. The summary requires no engine scan. |
| `handy services list` | Support `--lab` or `--all-labs` and filters `--name`, `--project`, `--recipe`, `--service`, `--status`, `--health`, `--managed` and `--fields`. Default to ID, name, status, health and ownership summary. |
| `handy activations list` | Return active and unresolved acquisitions, their targets, initiators and held instance IDs. |
| `handy start --recipe ID` | Accept exactly one of `--project`, `--recipe` or `--service`. Return a receipt containing operation and activation IDs. A recipe is the batch unit. |
| `handy start --recipe ID --dry-run --json` | Preview the transitive dependency graph, launch order and release order without creating an activation or receipt. |
| `handy start --recipe ID --wait-for ready --timeout 60s --json` | Acquire the recipe and observe the required services and one-shot jobs. JSON starts still require `--session` and `--request-id`. |
| `handy wait --activation ID --for ready --timeout 60s --json` | Observe readiness for a previously accepted activation without changing its claims. |
| `handy stop --activation ID` | Release one acquisition. Return per-instance stopped, retained, failed or already released outcomes when complete. |
| `handy operation get ID`, `handy operation wait ID` | Accept operation ID or original request UUID. Get returns the recorded state. Wait stops at a terminal state or deadline. |
| `handy operations list` | List recent operations, with optional state, target and initiator filters and a history cursor. |
| `handy integration preview --file FILE --json` | Review exact active versions, declared contracts, disposable lab data and observed capacity without contacting a gateway. |
| `handy logs --lab ID --service ID` | Read one bounded page. Support `--stream stdout\|stderr\|system`, `--since`, `--contains`, `--limit`, `--max-bytes` and `--cursor`. Omit service to read merged logs for the selected lab. |

Use exact IDs for mutations. List commands provide names for discovery. Multiple filters narrow results together. Resolve nested recipes on the server and return each matching instance once. Reject unrecognized fields and unsupported filters. Preserve status, IDs and pagination metadata even when a caller selects fields.

Paged lists accept `--limit` and `--cursor`. They return 50 records by default, up to 200. History sorts by descending creation time and operation ID. Other lists use stable ID order. Continuation follows the original scope and filters. Incompatible cursors fail, and a changed configuration can reset pagination. The lab identity list is bounded and unpaged. `--all-labs` cannot be combined with `--cursor`. For paged discovery across labs, list their IDs and page through each with `--lab ID`.

Before creating or starting resources, agents should enumerate the shared project and recipe catalog, inspect candidate definitions and resolve recipe members, then inspect services and activation claims in the intended lab. Compare exact IDs, bindings, versions and observable readiness to the requested use; matching names alone are insufficient. Use `start --dry-run` to review proposed acquisitions without starting them. A subsequent start is a mutation that creates its own activation and may launch missing dependencies or execute configured commands. Preserve other owners' claims. Sanitized or unavailable fields cannot establish private configuration, application compatibility or the absence of external processes; obtain missing facts through an approved path. The [agent guide](../agent-guide.md#inspect-before-creating-or-starting) provides the scoped commands.

**Logs.** Count the UTF-8 bytes of serialized page JSON. Default to 50 entries and 16 KiB for the CLI. Keep the existing server ranges of 1–1,000 entries and 1 KiB–1 MiB. Match literal text after redaction. Interpret `--since` as RFC 3339 or a relative duration such as `5m` anchored on the first page. Treat stderr as a stream, not a severity. Defer `--level` until a source supplies structured severity. Encode the session, sequence and filter identity in the CLI cursor. Changing the lab, service, stream, time or text filter starts a new query with a new cursor. Report `hasMore`, `gap` and `reset` explicitly.

Measure the minified page under `data` after redaction and bounded cursor encoding. The CLI envelope, trailing newline and MCP frame have separate overhead. Preserve the original MCP page budget. Advance over nonmatches, never past a matching entry left out of the page. Return `LOG_BUDGET_TOO_SMALL` if the smallest valid page cannot fit. The desktop Console uses a separate latest-first history view and follows live output. Its older-page cursor is internal to the desktop. Use `data.cursor` from the CLI response for the next forward page.

## Machine contract

With `--json`, write one UTF-8 JSON object to stdout, including on failure. Use stderr only for optional human diagnostics. Do not print ANSI, spinners or debug logs to stdout. Keep human output short without the flag. The examples below show the CLI envelope. The MCP wire format stays separate.

```json
{"version":1,"ok":true,"sessionId":"<session>","revision":42,"data":{"operationId":"<operation>","activationId":"<activation>","requestId":"<request>","state":"queued"}}
```

```json
{"version":1,"ok":false,"sessionId":"<session>","error":{"code":"WAIT_TIMEOUT","message":"Operation is still running"},"data":{"operationId":"<operation>","requestId":"<request>","state":"running"}}
```

| Exit | Meaning |
| --- | --- |
| 0 | Read succeeded, intent accepted, or requested wait succeeded. Inspect `state` for a non-waiting operation. |
| 2 | Invalid arguments, invalid definition or unsupported option |
| 3 | Runtime unavailable, disconnected or access denied |
| 4 | Missing target, stale session/revision, ambiguous binding or request conflict |
| 5 | Failed, interrupted or partially completed operation when waiting |
| 6 | Wait deadline expired. The accepted operation may still be running. |
| 1 | Other failure, including an invalid response or storage error |

- Readiness waits return `READINESS_UNDEFINED` when a required long-lived service has no readiness probe. A client deadline ends observation. The accepted operation and its claims remain available through the original receipt.
- All machine lifecycle writes require `--request-id UUID` and `--session ID`. The caller saves both with the arguments before submitting. Interactive use can generate them and display the recovery key. Capture one fresh session from `status`. Allow the same arguments on a new connection to that desktop.
- On an uncertain response, look up the original request. Retry exactly with the saved session and key. A new runtime may return an existing receipt. Never turn a stale or unknown request into a fresh start without reconciling current state. A fresh attempt after a terminal failure uses a new UUID.
- Bound connection and initialization to 10 seconds total and individual tool calls to 30 seconds. `--wait` on start/stop uses the same bounded operation wait as `operation wait`. Default to 30 seconds using a monotonic clock, with a positive `--timeout` duration. Clip all in-flight requests, setup and backoff to the remaining deadline. Poll by ID inside the CLI. Return the last known IDs on timeout or disconnect. Exiting a wait does not cancel the action. Phase 2 acknowledges launch. [Phase 5](05-readiness.md) adds the explicit readiness condition.
- On a partial failure return the receipt, outstanding activation if any, and failed or blocked results. Show all results with `--verbose`. Keep error codes stable across human and JSON output. Omit unavailable session or operation fields on errors before connection or admission.

## Example agent workflow

The shell example uses `jq`. The host supplies a recipe ID, a fresh request UUID and a separate release UUID. Persist the session and request arguments in the caller's task state before starting. The failure branch leaves the run available for inspection. Reconcile the saved activation before cleanup.

```sh
set -eu
session=$(handy status --json | jq -er '.sessionId')
receipt=$(handy start --recipe "$recipe_id" --session "$session" --request-id "$start_uuid" --json)
operation=$(printf '%s' "$receipt" | jq -er '.data.operationId')
activation=$(printf '%s' "$receipt" | jq -er '.data.activationId')
if result=$(handy operation wait "$operation" --timeout 60s --json)
then
  printf '%s\n' "$result" | jq '.data.state'
else
  wait_status=$?
  printf '%s\n' "$result" | jq '{error, operation: .data.operationId, state: .data.state}'
  handy services list --recipe "$recipe_id" --status failed --fields id,name,status --json
  exit "$wait_status"
fi
handy stop --activation "$activation" --session "$session" --request-id "$stop_uuid" --wait --json
```

Use a failed service ID with `handy logs --service ID --since 5m --limit 20 --max-bytes 8192 --json`. Return the failing service, reason and relevant lines to the model. Keep intermediate pages in the host. Do not infer readiness from an empty failed list.

## Later mixed-source and lab operations

Phase 4 binding inspection and switch previews must distinguish a published digest, an existing local immutable image ID, a verified worktree revision and an explicitly approved local build. Discovery from commit to published digest is an explicit read; CI test status alone cannot select an image. Pull and build are separate explicit actions with bounded output and time, and a missing image never triggers either. Build approval binds the exact commit, recipe, context, limits and credential references. CLI and MCP return sanitized provenance and actual runtime version evidence without secret values.

The desktop version picker and CLI/MCP expose the same scoped operations: list local and configured-registry candidates for a stable lab and service ID, explicitly refresh with filters and pagination, preview current → candidate, switch the exact instance and restore its previous selection. Results identify candidates, PR/commit/tag associations, immutable digest or local image ID, platform, date, provenance and current/previous state. Tested-only CI results are not selectable; archived blobs need explicit verified import. Preview discloses any pull and shared-owner conflicts. A switch may pull only the disclosed digest, verifies before stopping, and applies a temporary override to that lab service. Restore follows the same preflight and ownership checks. Exact command names and schemas ship with phase 4.

Ordinary start remains selective. Verified local artifact matches avoid network and rebuild; reuse requires current generation and health evidence. An opt-in integration plan reports version and compatibility inventory, resource headroom and sanitized test receipts separately from health and provenance.

Phase 6 adds lab snapshot and restore preview/apply operations scoped to an exact lab. The preview reports unavailable inputs, affected instances, shared owners and preserved data. Apply revalidates the preview and never implicitly fetches, pulls, builds, checks out or starts. Restore does not recreate authority or overwrite data. Exact command spelling and schemas ship with those phases.

## Portable recipe transfer

| Command | Result |
| --- | --- |
| `handy recipes export (--recipe ID \| --project ID) --json` | Returns `data.bundle`, `data.omissions` and `data.missingBindings`. |
| `handy recipes import preview (--input PATH \| --stdin) [--reuse JSON] --json` | Validates at most 256 KiB of UTF-8 JSON and returns `data.previewId`, additions, explicit reuse, missing bindings and `data.configRevision`. |
| `handy recipes import apply --preview ID --session ID --config-revision N --request-id UUID --json` | Applies the reviewed graph and stores the exact ID mapping for retries. |

Export requires local automation. Import preview and apply also require **Allow definition edits**. The MCP preview takes the raw JSON text as `bundleJson` so duplicate fields can be rejected. See the [transfer walkthrough](../agent-guide.md#transfer-a-portable-recipe).

## Verification

- [ ] Run the built binary through core integration tests with an authenticated endpoint. Assert a single parseable document, exit codes, help without a desktop, access rotation, unknown arguments, repeated keys, conflicting requests, timeout and reconnect.
- [ ] Run the same read and mutation paths through the desktop, CLI and a separate MCP client. Check that filtering happens before transfer, default projections omit history, and missing permissions cannot be bypassed.
- [ ] Compare minified UTF-8 response bytes for full snapshot, status, one failed service and one filtered log page on the same fixture. Repeat with thousands of old receipts. Status and a fixed-size filtered page must stay bounded as history grows. Report payload bytes separately from any agent host's measured tokens.
- [ ] Document real install locations and how to use an explicit binary path on Linux, macOS and Windows. Verify paths with spaces, default discovery and long Unix home directories. Check packaged terminal invocation, exit status and stdout on each platform where a runner is available.

## Optional integration checks

Provide a scenario JSON with explicit component roles, immutable version expectations,
declared contract compatibility, per-component, build and helper budgets, disposable
datasets and the test identity. Include measured available CPU, memory, swap and PID
headroom in the scenario. Missing measurements remain unknown. Extra dependencies,
missing runtime evidence and insufficient capacity block the check without expanding
the selected graph.

The desktop can approve a previewed check with a disposable test bearer. The approved
gateway must use a numeric loopback endpoint and declare that TCP port in the selected
lab. Handy compares the authenticated response with the expected fixture effect and
checks the explicitly expected 401 or 403 for a separate unauthenticated read. The
saved integration receipt contains operation statuses, sanitized scope and version
evidence. Migrated scenarios also require evidence from an explicit successful
rollback check of the previous fixture data and artifact. The check never migrates,
restores, provisions or stops services.

## Resource management

`handy resources status|usage|policy|storage` selects one lab with `--lab ID`. Use `--engine-service ID` with storage to include an explicitly selected approved local Docker engine. Use `resources plan` with exactly one of `--project ID`, `--recipe ID` or `--service ID`. Resource reads accept `--fields FIELD,...` for top-level data fields and retain scope and revision metadata.

`handy resources preview (--file PATH | --stdin)` reviews a local policy batch. `handy resources apply --preview ID --session ID --config-revision N --policy-revision N --request-id UUID` applies that review. Both commands require **Allow definition edits**. An exact retry returns the original result. The [agent guide](../agent-guide.md#inspect-and-review-resource-budgets) shows the batch schema, command examples and matching MCP tools.
