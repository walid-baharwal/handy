# Handy agent control

The CLI and MCP use the running desktop under the same local account. See the [agent guide](agent-guide.md) to locate the installed binary and connect without revealing the local credential.

## Access

| Desktop setting | What an authenticated agent can do |
| --- | --- |
| **Enable local automation** | Inspect definitions, labs, readiness, retained logs, resources, and exact operation receipts. Start an existing approved service or recipe, release an exact activation, and use existing scoped worktree and image lifecycle routes. |
| **Allow definition edits** | Preview and apply supported definition, recipe import, lab restore, and resource policy changes. New or changed execution still requires approval. |
| **Full agent control** | Use the explicitly allowlisted desktop actions through `handy control` or `handy_control`. Full control also grants **Allow definition edits** while it is active. |

All three settings start off in a new profile. Handy remembers the owner's choices across restarts. Turning off **Full agent control** restores the separately chosen **Allow definition edits** setting. **Rotate access** revokes the old credential and keeps all grants. Reopening Handy with automation enabled issues a fresh credential. Agents reconnect using the updated connection file in both cases.

Choose **Disable access** to revoke automation and clear both grants. Multiple authenticated clients share the same access tier. Revocation blocks later admissions. Inspect the receipt of an accepted operation before deciding whether to retry or release it.

Full control applies to all connected automation clients. It can run commands, change or delete definitions, use local paths, approve execution and configuration changes, and apply reviewed cleanup. Use it only with agents you trust. Preview, revision, ownership, verified target, and cleanup constraints still apply, as does explicit confirmation for actions that require it.

## Discover and call actions

Use the commands below under the same account and with the same connection as the desktop. Add `--connection "$CONNECTION"` before `control` if default discovery does not work.

```sh
handy control list --json
printf '%s\n' '{"labId":"default"}' |
  handy control get_snapshot --stdin --json
printf '%s\n' '{"labId":"default","request":{"maxEntries":20,"maxBytes":8192}}' |
  handy control read_log_history --stdin --json
```

`control list` returns action names and input examples under `data.actions`. Use an exact action name and a single UTF-8 JSON object, up to 256 KiB, through `--stdin` or `--file PATH`. The CLI reads the file on the client machine and sends its JSON object. After the owner approves an action marked destructive, pass `--confirm` separately from that object.

Confirmation applies to `apply_definition`, direct saves through `save_project` and `save_group`, reviewed worktree changes through `submit_binding_operation`, and scoped process changes through `configure_lab_process`. Check the running desktop's `destructive` flag for each action before sending it.

The equivalent MCP call uses `handy_control` with an outer `action`, `input`, and optional `confirm` flag.

```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"handy_control","arguments":{"action":"list","input":{}}}}
```

To release an activation through full control, take the exact activation and session IDs from the scoped snapshot, and generate a request UUID for this release.

```sh
handy control stop_activation --stdin --confirm --json <<'JSON'
{
  "labId": "default",
  "activationId": "ACTIVATION_ID",
  "requestId": "REQUEST_UUID",
  "expectedSessionId": "SESSION_ID"
}
JSON
```

Reuse the same UUID and inputs only for an uncertain delivery in the same runtime session. Use the receipt to confirm the outcome. Check logs and readiness separately. The desktop history action returns an opaque `olderCursor` for its `before` input. Standard `handy logs` and `handy_logs` use their own forward cursor.

## Create a stack in a fresh profile

Read `get_snapshot` first. Choose unused project and service IDs, use the returned configuration revision, and point `baseDir` to an existing local folder. This example reviews a harmless structured command on Linux.

```sh
handy control preview_desktop_project --stdin --json <<'JSON'
{
  "project": {"id":"example-stack","name":"Example stack","baseDir":"/absolute/existing/project","commandIds":["example-api"]},
  "commands": [{
    "id":"example-api",
    "projectId":"example-stack",
    "name":"Example API",
    "cwd":".",
    "execution":{"start":{"executable":"/usr/bin/printf","args":["Handy fixture\n"]}}
  }],
  "expectedConfigRevision":1
}
JSON
```

Replace the example revision with the current one. Review the returned diff before applying. Copy the preview ID, session ID and configuration revision from the response into the apply request, then generate a new request UUID.

```sh
handy control apply_definition --stdin --confirm --json <<'JSON'
{
  "request":{
    "previewId":"PREVIEW_ID",
    "expectedSessionId":"SESSION_ID",
    "expectedConfigRevision":1,
    "requestId":"REQUEST_UUID"
  }
}
JSON
```

A saved execution may be pending approval. Use `review_definition_trust` to get its service, configuration, and execution revisions. The agent view withholds arguments. Use the full structured execution you intended as `expectedExecution`, including any status and cleanup commands, when requesting approval.

```sh
handy control approve_definition_trust --stdin --json <<'JSON'
{
  "serviceId":"example-api",
  "expectedConfigRevision":2,
  "executionRevision":2,
  "expectedExecution":{"start":{"executable":"/usr/bin/printf","args":["Handy fixture\n"]}}
}
JSON
```

Replace the two example revisions with the reviewed values. A mismatch returns `EXECUTION_REVIEW_MISMATCH`. Legacy shell commands require owner review in the desktop and return `DESKTOP_EXECUTION_REVIEW_REQUIRED` to the agent. An approval does not start the service.

When the owner provides the exact new executable and arguments for a legacy service, follow the [structured execution replacement workflow](agent-guide.md#replace-a-legacy-service-with-structured-execution). It keeps the saved service ID and reviews the replacement before approval.

## Desktop coverage

| Workflow | Standard automation | Full control |
| --- | --- | --- |
| Inspect and run | Scoped snapshot, status, readiness, activation and receipt reads; start and exact activation release | `get_snapshot`, `get_operation`, `preview_launch_plan`, `start_target`, `stop_activation`, and `stop_target` for a desktop activation. Other owners keep their claims. |
| Logs | Bounded forward pages with filters | `read_logs`, `read_log_history`, and lab-scoped `clear_logs`. Review before clearing and avoid an automatic retry if newer entries may have arrived. |
| Shared definitions | Inspect and validate. Use **Allow definition edits** for preview and apply | `preview_desktop_project`, `preview_desktop_recipe`, `apply_definition`, `save_project`, `save_group`, `delete_project`, `delete_group`, `detect_commands`, and reviewed execution approval. |
| Worktree and readiness | Inspect approved bindings and preview or submit a targeted switch or restart | List and review execution bindings, preview binding changes, and review saved readiness settings and changes. Apply reviewed definition changes through `apply_definition`. |
| Container settings and registries | Inspect sanitized settings and previously approved sources; use approved image lifecycle operations | Review container settings, configure scoped bindings and registry sources, save or remove approved endpoints, and approve or submit exact reviewed builds. Settings reads omit private input values. Supply reviewed complete inputs for a replacement. |
| Labs and portability | Lab identity and snapshots, metadata restore with editing permission, portable bundle export and reviewed import | Review cleanup, configure local process bindings, preview and apply snapshot restore, and exchange bundles and snapshots as JSON rather than opening native dialogs. |
| Resources and integration | Resource views, estimates, approved read-only probes, reviewed resource policy edits, and integration preflight | Standard resource commands remain available. The action list includes reviewed integration preview, verification, and receipts. Use synthetic credentials for a disposable integration fixture. |
| Close and quit | Desktop window and tray actions | Confirm `quit_handy` with an empty input. It requests the same graceful shutdown as the desktop and closes the current automation connection while keeping saved grants. It may disconnect before the reply is delivered. The desktop remains open if managed cleanup cannot be confirmed. |

The action list is authoritative for the running build. Native file pickers, window and tray presentation, enabling automation, rotating credentials, and changing permission settings remain desktop operations. A control request cannot select an arbitrary Tauri command or turn off cleanup checks.

Use `preview_portable_export` or `snapshot_lab` to obtain data for a client-side file. Send portable bundle content to `preview_portable_import` and a snapshot object to `preview_lab_restore`. The native open and save dialogs are separate from those operations. Use the typed `handy resources` commands or `handy_resources_*` tools for status, usage, planning, storage, or policy work.
