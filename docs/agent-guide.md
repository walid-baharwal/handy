# Handy local automation guide

## Find the installed CLI

The Handy desktop executable also provides the CLI. Run these offline checks in the same shell or agent host you will use for automation.

```sh
command -v handy
handy --version
handy --help
handy services list --help
```

On Fedora, a user-local install can appear in the application menu before `handy` is available on `PATH`. If the install provides `~/.local/bin/handy`, make sure the agent host includes `~/.local/bin` on its `PATH`. Otherwise, inspect the installed launcher to find its executable. For a user-local launcher named `handy-local.desktop`, the following command prints its launch entry.

```sh
grep '^Exec=' "${XDG_DATA_HOME:-$HOME/.local/share}/applications/handy-local.desktop"
```

Use the executable path from the launcher. A versioned install can point into `~/.local/opt/handy/`. Pass that path as a quoted command. To use the `handy` examples in this guide without changing the install, define a function for the current shell.

```sh
HANDY_BIN='/absolute/path/to/the/installed/handy'
"$HANDY_BIN" --version
handy() { "$HANDY_BIN" "$@"; }
```

Use the absolute executable path for an MCP host or agent runner that does not inherit your shell configuration. Recheck the launcher after changing versions.

## Connect to the desktop

Open **Handy** from the application menu. The **handy •••** menu shows the running version. Ask the desktop owner to choose **Enable local automation** in the top bar if it is off. The CLI and MCP connect to that running desktop under the same local account. Automation is off in a new profile. Handy remembers the owner's access and grant choices across restarts. **Automation settings** shows the connection file path while access is enabled and contains **Allow definition edits** and **Full agent control**. Ordinary inspection and lifecycle calls use the main automation permission. Use the lowest grant that covers the reviewed work.

The default Linux connection file is `${XDG_DATA_HOME:-$HOME/.local/share}/app.handy.desktop/ipc/connection.json`. When the agent and desktop use different data-directory settings, set `CONNECTION` to the path shown in **Automation settings**. Pass only the path. The file contains the local access credential, so keep its contents out of prompts, terminal output and shared artifacts.

```sh
handy --connection "$CONNECTION" status --json
```

For a local MCP client, configure the installed executable with arguments `mcp` or `mcp --connection /absolute/path/to/connection.json` and use stdio transport. Reconnect after **Rotate access** or after reopening Handy. Both issue fresh credentials when automation is enabled and keep the owner's grants. **Disable access** revokes automation and clears both grants, so the owner chooses any extra grants again when enabling it. Existing activations stay in place when access is rotated or disabled.

Use `handy labs list --json` to match the owner's **Run environment** to a lab ID. Pass that ID explicitly to lab-scoped calls. The desktop picker and list filters do not supply arguments to an agent. A desktop **Stack** corresponds to a project definition. Use **More** on the matching service row for the service ID. To compare owners, open **Activity** in that lab and match the activation ID to `handy activations list`.

Start with read-only discovery, then use an explicit target, session and request UUID for any authorized lifecycle change.

```sh
handy status --json
handy recipes list --json
handy labs list --json
handy services list --lab LAB_ID --status failed --fields id,name,status --json
handy start --lab LAB_ID --recipe RECIPE_ID --session SESSION_ID --request-id START_UUID --json
handy activations list --lab LAB_ID --json
handy operation get OPERATION_ID --json
handy stop --lab LAB_ID --activation ACTIVATION_ID --session SESSION_ID --request-id STOP_UUID --json
```

Use IDs returned by list commands and the current session ID returned by `handy status`. Generate a new request UUID for each action. A start creates an activation; stop releases that activation, preserving services held by other owners. Configured start and cleanup commands may have side effects. Capture the operation and activation IDs, inspect the receipt, and use `handy operation wait ID` when a terminal outcome is needed. Reuse the same `--request-id` UUID after uncertain delivery, and query the receipt before retrying. Do not automatically replay work after a runtime restart.

JSON mode returns structured results. Exit codes are 0 for success, 1 for other failures, 2 for invalid arguments, 3 for unavailable or denied access, 4 for missing or conflicting requests, 5 for a failed operation and 6 for a wait deadline. Read the operation outcome in `data.state`. Use an explicit readiness wait when a workflow needs readiness evidence. See the [CLI contract](plan/cli.md) for limits and the [backup instructions](../README.md#backups-and-upgrading) before upgrading or restoring a profile.

## Use owner-approved desktop actions

Ask the owner to enable **Full agent control** in **Automation settings** for tasks that need an allowlisted desktop action. Discover actions from the connected desktop. Use each descriptor's exact `action`, input example and schema, when supplied, and destructive flag. The narrower commands in this guide remain available through their own access controls. See the [desktop control guide](agent-control.md).

```sh
handy control list --json
handy control get_snapshot --stdin --json <<'JSON'
{"labId":"default"}
JSON
```

For an action, supply one UTF-8 JSON object up to 256 KiB with `--stdin` or `--file PATH`. Use the same camelCase keys accepted by the desktop action. Pass the action's input object directly. The CLI adds the MCP envelope. `--json` returns one standard response with the action result inside `data`. Keep local inputs in private files or on stdin and use approved references for secrets.

To create or update a project, use `preview_desktop_project` with `{project, commands, expectedConfigRevision}`. Use `get_project` with `{id}` to read an existing stack and its current configuration revision. Omit `commands` for a project-only edit that preserves the saved service list and execution settings. When supplying `commands`, include every service that should remain and match `project.commandIds` to the ordered IDs.

Review the diff with the owner, including any services the preview removes. Once approved, run `handy control apply_definition --file apply-request.json --confirm --json` with `{request: {previewId, expectedSessionId, expectedConfigRevision, requestId}}` in the file. Keep the input and original request UUID to recover from uncertain delivery. For removal, discover `delete_project` and confirm the exact project ID and current `expectedRevision` with the owner before passing `--confirm`.

Full-control `save_project`, `save_group`, `submit_binding_operation`, and `configure_lab_process` also require `--confirm` after owner approval. Consult `data.actions[].destructive` in `handy control list --json` for each action on the running desktop.

Full agent control stays enabled across restarts and credential rotation. Ask the owner to turn it off when the task completes. The separately chosen definition-edit grant still applies when Full agent control is turned off. To revoke all automation access and grants, use **Disable access**.

### Replace a legacy service with structured execution

Use this path when the owner provides the exact executable and arguments for a saved service. Legacy shell text stays private and requires review in the desktop when the service keeps using it.

1. Call `get_project` with `{id}`. Keep the returned `data.project`, the full ordered `data.commands` array, and `data.configRevision`.
2. Keep the existing service ID and add `execution: {start: {executable, args}, status?, cleanup?}` to just that service row. If supplied, `status` and `cleanup` each use their own `{executable, args}`. Use only values the owner has reviewed. The withheld legacy shell markers can stay in the command rows returned by `get_project`.
3. Send `preview_desktop_project` with the saved `project`, the updated complete `commands` array, and `expectedConfigRevision` set to `data.configRevision`. Review the exact replacement with the owner, then apply that preview with `control apply_definition --confirm` and the usual session, revision, preview, and request IDs.
4. Call `review_definition_trust` with `{serviceId}` after applying. Use its `configRevision` and `executionRevision` in `approve_definition_trust` with `{serviceId, expectedConfigRevision, executionRevision, expectedExecution}`. Supply the exact structured execution from step 2 as `expectedExecution`. If Handy reports a mismatch, inspect the current review before any retry. Approval and starting the service are separate actions.

## Inspect before creating or starting

Search the existing shared configuration before proposing another project, recipe or service. When an exact service ID is already known, begin with `handy definitions inspect --service SERVICE_ID --json` and `handy services list --lab LAB_ID --service SERVICE_ID --json`. When you know part of a name, narrow the selected lab first:

```sh
handy services list --lab LAB_ID --name TEXT --fields name,ownership,reuseAction --json
```

The name filter is a case-insensitive substring search over redacted labels. MCP callers can pass `compact: true`, `labId` and `name` to `handy_list_services`. `reuseAction` suggests what to inspect next; it does not establish compatibility or authorize a mutation. Names are hints, not proof that definitions are equivalent. Follow continuation cursors with the same filters. For paged discovery across labs, list the labs and page through each with `--lab LAB_ID`. The CLI rejects `--all-labs` with `--cursor`. If targeted search does not identify a candidate, inspect the broader catalog and the intended lab's runtime separately:

```sh
handy projects list --json
handy recipes list --json
handy labs list --json
handy labs inspect --lab LAB_ID --resources --json
handy definitions inspect --recipe RECIPE_ID --json
handy services list --lab LAB_ID --recipe RECIPE_ID --json
handy activations list --lab LAB_ID --json
handy start --lab LAB_ID --recipe RECIPE_ID --dry-run --json
```

Use `handy definitions inspect --service SERVICE_ID --json` for each relevant service. Compare its purpose and dependencies with the request, then use scoped binding and image views where applicable to review the selected worktree or immutable image, local requirements and compatibility. `services list --recipe` filters recipe membership; inspect the dry-run acquisitions as well for transitive prerequisites. The dry run shows the dependency and release order and proposed acquisitions; it does not create an activation or prove an application will be ready. Check the exact `instanceId`, health, managed state and acquisition count in the selected lab. Match `currentInstanceIds` in activation results to that instance to understand current claims. A stopped definition is not a running instance, and an observed external service is not necessarily managed by Handy.

Prefer a compatible existing definition rather than making a duplicate. Reusing an existing running generation through a start creates a separate activation claim; it is not a read-only inspection. It can also launch missing dependencies or run configured commands. Review the plan and obtain any approval required for the requested action before submitting it. Keep the returned activation ID and release only the claim you created or were explicitly asked to release. Never stop or replace another owner's acquisition merely to make a shared instance available; ask its owner when coordination is needed.

The optional lab resource summary reports recorded local state, not live-verified inventory. A resource with no current claims is not necessarily empty or safe to reuse. These views are sanitized and bounded. They may not reveal private paths, credentials, data contents, application-level compatibility or every external process, and observations can change after a read. Unknown, missing, redacted or stale data is not evidence of compatibility or availability. Ask the owner or use an approved inspection path for the missing facts; create a new definition or resource only when it is actually needed and authorized. MCP callers use `handy_list_projects`, `handy_list_recipes`, `handy_lab_list`, `handy_lab_inspect`, `handy_definition_inspect`, `handy_list_services`, `handy_list_activations` and `handy_launch_plan` with the corresponding exact IDs and lab scope. Set `resources: true` on `handy_lab_inspect` for the summary, and `compact: true` for filtered or paged project, recipe and service MCP lists. Follow cursors only on paged reads; the lab list itself is bounded and unpaged.

The optional `resources.recovery[]` entries describe startup checks for interrupted container and process runs with `serviceId` when known, `observation` and `nextStep`. For `RECOVERY_REQUIRED`, choose **Manage → Inspect resources** in the affected lab. Review the [recovery steps](user-guide.md#review-an-interrupted-run) for that resource. A local process requires independent verification that it stopped. Handy does not automatically adopt or remove interrupted resources.

Interrupted local processes appear as `processUnknown`. Independently verify that the named process has stopped before selecting **I verified … has stopped** and **Clear process review** in the desktop app. With Full agent control, use the [confirmed recovery actions](agent-control.md#review-interrupted-runs). Ordinary automation can inspect these records only.

For an external service reporting `unknown` with `checkStatus`, follow [Existing Compose service](agent-control.md#manage-a-pre-existing-compose-service) to verify the exact service before starting it.

## Inspect logs and readiness

In the desktop, choose the lab and open **Console**. It opens at the latest retained output and follows live output. Select a service or search the text, then scroll up or choose **Load older logs** when more history is available. Use **Jump to latest** after browsing. **Clear lab logs** applies to the selected lab, including lines outside the current service or text filter.

From the CLI, request a recent time window when diagnosing a failure. The first CLI page starts with the earliest retained match in that window. It returns a bounded page and exits.

```sh
handy logs --lab LAB_ID --service SERVICE_ID --since 5m \
  --stream stderr --limit 20 --max-bytes 8192 --json
handy wait --lab LAB_ID --activation ACTIVATION_ID --for ready --timeout 60s --json
```

Follow `data.cursor` with `--cursor` when `data.hasMore` is true. Keep the same lab, service, stream, time and text filters, and start a new query when filters change. A `gap` or `reset` means part of the earlier sequence is unavailable for that cursor. Logs are redacted, bounded and held for the current runtime session. Empty results can also mean no entries matched the filters. `stderr` is a stream; evaluate actual errors using the receipt, readiness and relevant output together. A readiness wait observes existing claims and its timeout leaves them in place.

## Switch one worktree

Approve worktree bindings in the desktop. Use the service ID to list its approved bindings, then take the exact instance ID from `services list`.

```sh
handy services list --lab LAB_ID --service SERVICE_ID --json
handy bindings list --lab LAB_ID --service SERVICE_ID --json
handy bindings inspect --lab LAB_ID --binding BINDING_ID --json
handy bindings preview --instance INSTANCE_ID --binding BINDING_ID --json
handy switch --instance INSTANCE_ID --binding BINDING_ID --preview PREVIEW_ID \
  --session SESSION_ID --request-id REQUEST_UUID --wait --json
```

Use the session and preview IDs returned by the preview. A switch requires a sole activation owner. Release competing activations through their owners before retrying. The receipt reports the replacement and any restoration outcome. Reuse the original request UUID after uncertain delivery. To restart with the instance's selected binding, use `handy restart --instance INSTANCE_ID --session SESSION_ID --request-id REQUEST_UUID --wait --json`.

## Select and restore one container image

Use a disposable Handy profile with an approved local Docker binding, two locally cached fixture images listed as candidates, and one managed activation of a container service. In the desktop, use **Versions** to review the current and previous image and configure registry sources. The Bash examples use `jq` and `uuidgen`. Run `handy labs list --json` and set `lab` to the fixture’s lab ID. Run `handy services list --lab "$lab" --json` and set `service` to the fixture service’s `id`. Keep the returned `instanceId` for ownership checks and set `session` to the response’s top-level `sessionId`. Use the same lab for every read. An image preview targets exactly one lab and service.

```sh
handy images list --lab "$lab" --service "$service" --json
handy images refresh --lab "$lab" --service "$service" --json > fixture-images.json
jq -e '.data.candidates[] | select(.availability == "selectable") |
  {candidateId, sourceId, evidence, artifact}' fixture-images.json
```

Refresh inspects the configured local engine and refreshes cached catalog entries. Use `images discover` for a live lookup against an approved registry source. Review the candidate's immutable `artifact.identity`, platform and provenance. A selectable published candidate can still require a pull. Set `candidate` to the reviewed `candidateId` for the other cached image. The list response also contains the current image and, after a successful replacement, the previous image. Use its `data.nextCursor` with the same `images list` filters for subsequent pages.

### Verify refusal with two fixture acquisitions

Start a second acquisition of the disposable service with a **new** request UUID. Keep its receipt so you can identify the exact acquisition this test created.

```sh
handy start --lab "$lab" --service "$service" \
  --session "$session" --request-id "$(uuidgen)" --wait --json > fixture-extra.json
handy services list --lab "$lab" --service "$service" --fields ownership --json
handy images preview --lab "$lab" --service "$service" --candidate "$candidate" --json
```

The service should report two acquisitions. The last command should exit 4 with `INSTANCE_SHARED` and leave the image unchanged. To inspect the owners, run `handy activations list --lab "$lab" --json` and match the exact `instanceId` against each activation's `currentInstanceIds`. Handy counts owners per lab and instance, so each lab keeps its own acquisitions. Ask the owners before changing their acquisitions. In this fixture, release only the extra acquisition that the test created and confirm one owner remains. If the fixture also runs the service in a second lab, capture that lab’s `images list` result before the switch and compare `data.current.identity` after the switch and restore. Its identity should stay the same.

```sh
extra=$(jq -er '.data.activationId' fixture-extra.json)
handy stop --lab "$lab" --activation "$extra" \
  --session "$session" --request-id "$(uuidgen)" --wait --json
```

### Apply the reviewed switch and restore

```sh
handy images preview --lab "$lab" --service "$service" --candidate "$candidate" \
  --json > fixture-switch-review.json
jq -e '.data | {labId, serviceId, generationId, current, candidate, pullRequired, readinessDeadlineMs, expiresAt}' \
  fixture-switch-review.json
```

Check the reviewed scope, candidate and generation before applying. For the cached fixture, proceed only when `pullRequired` is false. For a real approved published image that requires a pull, obtain explicit consent and create a fresh preview with `--allow-pull` for that digest. Review the new preview before using it. Handy verifies the prior local image and prepares the intended image before it stops the original container.

```sh
switch_preview=$(jq -er '.data.previewId' fixture-switch-review.json)
switch_session=$(jq -er '.sessionId' fixture-switch-review.json)
switch_request=$(uuidgen)
handy images switch --preview "$switch_preview" --session "$switch_session" \
  --request-id "$switch_request" --wait --json
handy images list --lab "$lab" --service "$service" --json
```

When the preview includes `readinessDeadlineMs`, Handy keeps the switch or restore operation running after launch until the new generation passes its local probe or the deadline expires. Inspect `data.readiness` for the generation and phase. A successful `started` result without a probe confirms launch only. A `ready` result confirms a passing probe. A client wait timeout does not stop the operation.

If the operation fails with `REPLACEMENT_NOT_READY`, the launched image remains selected. Check its logs and current health. If you choose to restore, review the previous image as shown below. Restoring an image does not restore database contents. Check schema compatibility first.

If delivery is uncertain or the wait expires, use `handy operation get "$switch_request" --verbose --json` before retrying. Retry the same intent with the original preview, session and request UUID. If the server reports `IMAGE_PREVIEW_CHANGED`, read current state and create a fresh preview. Treat a failed replacement receipt as a failure even when it reports `REPLACEMENT_RESTORED`. Check the final selected image and operation result.

```sh
handy images preview --lab "$lab" --service "$service" --restore \
  --json > fixture-restore-review.json
jq -e '.data | {labId, serviceId, current, candidate, restoring, pullRequired, readinessDeadlineMs}' \
  fixture-restore-review.json
```

Confirm `restoring` is true and the candidate is the recorded prior identity and platform. After review, apply with a new request UUID and the restore preview's session.

```sh
restore_preview=$(jq -er '.data.previewId' fixture-restore-review.json)
restore_session=$(jq -er '.sessionId' fixture-restore-review.json)
restore_request=$(uuidgen)
handy images restore --preview "$restore_preview" --session "$restore_session" \
  --request-id "$restore_request" --wait --json
handy images list --lab "$lab" --service "$service" --json
```

Restore changes the image selection only. Use the separate lab snapshot controls for lab state. If the prior image requires an explicitly approved pull, create and review a new restore preview with `--allow-pull`. Use the original restore request UUID for an uncertain retry.

MCP clients use `handy_image_list` or `handy_image_refresh` with `labId` and `serviceId`, then `handy_image_preview` with the same scope, `expectedSessionId`, and either `candidateId` or `restore: true`. Use `pullRequested: true` only in a new preview after explicit consent. Submit `handy_image_switch` or `handy_image_restore` with `previewId`, `expectedSessionId` and `requestId`, then poll `handy_operation` with `id` set to the operation ID or request UUID. A desktop preview stays in the desktop. An agent should create its own preview through CLI or MCP.

### Replace a service in a connected lab

The desktop owner chooses **Internal bridge** and a stable DNS alias for each approved member in one named lab. Handy verifies membership on the approved local engine. Services share an internal network only when their bindings opt in to the same lab and engine. Peers should authenticate callers where the application requires it. A stable alias lets peers connect again after a switch. Expect a brief reconnect window for open connections.

Use the same `images list`, `images preview`, `images switch` and `images restore` commands above. List reports `data.connectivity` for the selected lab and service. Review the mode, alias, approved peers and observed attachment in list and preview before applying. Check the operation result and the new generation's verified network alias when present. Check current health through the activation or service status after the operation ends. A rollback or pending cleanup is part of the operation outcome. The CLI and MCP can inspect and apply the same reviewed image change. Network configuration and cleanup decisions stay with the desktop owner.

For local inputs, read `data.serviceSettings` in the same image list and preview. It reports the selected lab and service, settings revision, approved loopback publication when present, and counts or presence for local input categories. File and mount paths, reference names, environment variables and values stay in the desktop. Ask the owner to review any required local settings and approve the exact candidate or restore image before repeating a blocked preview. Resource and image approval are scoped to the recipient lab. The emulator configuration, when present, uses an explicit same-lab endpoint.

To share the original setup after a switch, use portable recipe export rather than a live lab snapshot. See the [reviewed baseline setup notes](portable/README.md#share-a-reviewed-main-baseline).

## Discover published images and observe approved endpoints

Use a source ID configured in the desktop and the exact commit you want to verify. Discovery reports qualifying publication evidence without pulling the image.

```sh
handy images discover --lab LAB_ID --service SERVICE_ID --source SOURCE_ID --commit COMMIT_SHA --json
handy endpoints list --json
handy endpoints inspect --endpoint ENDPOINT_ID --json
handy endpoints observe --endpoint ENDPOINT_ID --json
```

Endpoint observation sends a bounded HEAD request to the approved scheme, host, port and path. The result contains the status code and timing. Redirects, credentials and response bodies stay outside the observation.

### Review a committed offline image build

Use `handy images build preview --file BUILD_INPUT.json --json` or pass the JSON through `--stdin`. Use the exact lab, service, approved worktree binding and current session. The worktree must be clean at the full lowercase commit ID. Use paths relative to the commit for `context` and relative to that context for `dockerfile`. The configured Git must support `git archive --mtime`.

For a disposable fixture, commit a `Dockerfile` containing `FROM scratch` and `COPY fixture.txt /fixture.txt`, together with the fixture file. The request fields are:

```json
{
  "labId": "LAB_ID",
  "serviceId": "SERVICE_ID",
  "bindingId": "BINDING_ID",
  "expectedSessionId": "CURRENT_SESSION_UUID",
  "recipe": {
    "commit": "FULL_LOWERCASE_COMMIT_ID",
    "context": ".",
    "dockerfile": "Dockerfile",
    "platform": "linux/amd64",
    "network": "none",
    "memoryBytes": 134217728,
    "cpuCount": 1,
    "useCache": false
  }
}
```

Every stage starts from `scratch`. Stage references in `COPY --from` point to earlier stages. Leave credential references out, keep arguments public, and use the approved local Docker engine with classic builder support. The agent preview reports the recipe and archive digests, Linux platform, limits and argument names. Open the build editor in the desktop, create a preview from those same inputs, and compare its recipe and archive digests before approving and running it. Check the returned operation before repeating an unconfirmed build.

## Transfer a portable recipe

Discover the recipe ID in the source profile. Export returns the bundle in `data.bundle` along with omissions and required bindings. Use `--project PROJECT_ID` to transfer a project's selected graph. To save the bundle with `jq` after reviewing the export result:

```sh
handy recipes export --recipe RECIPE_ID --json > export-review.json
jq -e '.ok | select(. == true)' export-review.json >/dev/null &&
  jq -cj '.data.bundle' export-review.json > recipe.json
```

In the recipient desktop, enable **Local automation** and **Allow definition edits** before previewing and applying through the CLI or MCP. Use the recipient preview's `data.previewId`, top-level `sessionId` and `data.configRevision`.

```sh
handy recipes import preview --input recipe.json --json
handy recipes import apply --preview PREVIEW_ID --session SESSION_ID \
  --config-revision REVISION --request-id REQUEST_UUID --json
```

Use `--stdin` to pipe a bundle. The desktop also accepts a selected JSON file. A preview assigns fresh IDs by default. Supply `--reuse '[{"bundleId":"service-1","localId":"EXISTING_SERVICE_ID"}]'` to request explicit compatible reuse and include matching project, slot and dependency IDs as needed. The preview lists what remains to configure. After an uncertain apply, retry with the same preview, session, revision and request UUID to recover its stored mapping. A confirmed revision or mapping conflict requires a fresh preview.

In MCP, use `handy_recipe_export` with `target: {kind, id}`, `handy_recipe_import_preview` with `bundleJson` containing the raw JSON text and optional `reuse`, and `handy_recipe_import_apply` with `previewId`, `expectedSessionId`, `expectedConfigRevision` and `requestId`. The server accepts a bounded JSON document from the client. Complete local binding assignments and execution trust in the recipient desktop, then start the recipe explicitly. See the [portable schema and binding guide](portable/README.md).

## Inspect and review resource budgets

Use the existing desktop runtime and choose one lab. The CPU headroom is an estimate in millicores. Memory, swap, storage and VRAM are measured separately in bytes. An unavailable measurement carries a reason. Coverage varies by platform and device. Linux can report GPU devices and dedicated VRAM when the driver exposes those counters. NVIDIA devices can also be detected with VRAM unknown. Windows and macOS provide native RAM and CPU samples where supported. Managed native process usage is currently limited to Linux.

```sh
handy resources status --lab LAB_ID --json
handy resources usage --lab LAB_ID --json
handy resources plan --lab LAB_ID --recipe RECIPE_ID --json
handy resources policy --lab LAB_ID --json
handy resources storage --lab LAB_ID --json
```

Use exactly one of `--project`, `--recipe` or `--service` with `plan`. The forecast counts transitive dependencies and reports additional demand for the selected lab. Existing managed launches already affect the host sample. Check known shortfalls, unknown values and lifecycle blockers separately. A start forecast is advisory. Usage only attributes samples to verified managed generations. Storage defaults to the profile inventory. To include bounded information from an approved local Docker engine, specify the exact service with `handy resources storage --lab LAB_ID --engine-service SERVICE_ID --json`. Storage inspection and retention guidance are read-only. To retrieve a smaller reply, use `--fields` with supported top-level data fields from the unfiltered response. Scope and revision metadata remain available.

For example, review two lab-specific requests with the current `configRevision` and `policyRevision` from `resources policy`. The example uses 250 millicores and 256 MiB for an API and 500 millicores and 512 MiB for a worker:

```json
{
  "labId": "default",
  "expectedConfigRevision": 7,
  "expectedPolicyRevision": 2,
  "changes": [
    {"serviceId":"API_ID","scope":"lab","request":{"cpuMillis":250,"memoryBytes":268435456}},
    {"serviceId":"WORKER_ID","scope":"lab","request":{"cpuMillis":500,"memoryBytes":536870912}}
  ]
}
```

Enable **Allow definition edits** in the desktop. Save the request as `budgets.json` or pass it on stdin. Review the returned changes before applying. Use the preview's session ID, its two revisions, and a new request UUID.

```sh
handy resources preview --file budgets.json --json
handy resources apply --preview PREVIEW_ID --session SESSION_ID \
  --config-revision CONFIG_REVISION --policy-revision POLICY_REVISION --request-id REQUEST_UUID --json
handy resources plan --lab default --recipe RECIPE_ID --json
```

An omitted or null request and limits remove that override and restore inheritance. A service default applies across labs unless a lab override supplies a different request. An uncertain apply can be retried with the original preview, session, both revisions and request UUID. If the policy or config changed before application, read current values and create a fresh review. Managed Docker support determines hard-limit enforcement. Native processes and remote observations provide no hard-limit enforcement in Handy.

The matching MCP tools are `handy_resources_status`, `handy_resources_usage`, `handy_resources_plan`, `handy_resources_policy`, `handy_resources_preview`, `handy_resources_apply` and `handy_resources_storage`. Reads accept `labId` and optional `fields`. Storage also accepts optional `engineServiceId` for that approved Docker engine. Plan also needs a `target` with `kind` set to `project`, `group` or `command` and its `id`. Preview accepts the batch shown above. Apply uses `previewId`, `expectedSessionId`, `expectedConfigRevision`, `expectedPolicyRevision` and `requestId`.
