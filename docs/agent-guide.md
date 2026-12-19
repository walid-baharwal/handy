# Handy local automation guide

Start Handy and enable **Local automation** in the desktop. The CLI and MCP connect to that desktop; they do not start a second runtime. Help works offline with `handy --help` and `handy <command> --help`. Use `--connection PATH` if the default profile is not discoverable.

```sh
handy status --json
handy recipes list --json
handy services list --status failed --fields id,name,status --json
handy start --recipe RECIPE_ID --session SESSION_ID --request-id REQUEST_UUID --json
handy activations list --json
handy operation get OPERATION_ID --json
handy logs --service SERVICE_ID --max-bytes 1024 --json
handy stop --activation ACTIVATION_ID --session SESSION_ID --request-id REQUEST_UUID --json
```

Use IDs returned by list commands and the current session ID returned by `handy status`. Generate a new request UUID for each action. A start creates an activation; stop releases that activation, preserving services held by other owners. Configured start and cleanup commands may have side effects. Capture the operation and activation IDs, inspect the receipt, and use `handy operation wait ID` when a terminal outcome is needed. Reuse the same `--request-id` UUID after uncertain delivery, and query the receipt before retrying. Do not automatically replay work after a runtime restart.

JSON mode returns structured results. Exit codes are 0 for success, 1 for other failures, 2 for invalid arguments, 3 for unavailable or denied access, 4 for missing or conflicting requests, 5 for a failed operation and 6 for a wait deadline. Logs are redacted and paged; follow the returned cursor for more. See the [CLI contract](plan/cli.md) for filters, limits and future commands, and the [backup instructions](../README.md#backups-and-upgrading) before upgrading or restoring a profile.

## Switch one worktree

Approve worktree bindings in the desktop. Use the service ID to list its approved bindings, then take the exact instance ID from `services list`.

```sh
handy services list --service SERVICE_ID --json
handy bindings list --service SERVICE_ID --json
handy bindings inspect --binding BINDING_ID --json
handy bindings preview --instance INSTANCE_ID --binding BINDING_ID --json
handy switch --instance INSTANCE_ID --binding BINDING_ID --preview PREVIEW_ID \
  --session SESSION_ID --request-id REQUEST_UUID --wait --json
```

Use the session and preview IDs returned by the preview. A switch requires a sole activation owner. Release competing activations through their owners before retrying. The receipt reports the replacement and any restoration outcome. Reuse the original request UUID after uncertain delivery. Use `handy restart --instance INSTANCE_ID` to restart with the instance's selected binding.

## Select one container image

Use the lab and service IDs for a container service that has an approved Docker binding. Listing reads the current catalog. Refresh explicitly to inspect the local engine and configured image records.

```sh
handy images list --lab LAB_ID --service SERVICE_ID --json
handy images refresh --lab LAB_ID --service SERVICE_ID --json
handy images preview --lab LAB_ID --service SERVICE_ID --candidate CANDIDATE_ID --json
handy images switch --preview PREVIEW_ID --session SESSION_ID --request-id REQUEST_UUID --wait --json
```

The preview identifies the exact artifact and platform. If a published digest needs a pull, create a preview with `--allow-pull` and review that disclosure before applying. To return to the previous selection, preview with `--restore` in place of `--candidate`, then apply that preview with `images restore`. Both operations are scoped to one service and require a sole activation owner.

## Discover published images and observe approved endpoints

Use a source ID configured in the desktop and the exact commit you want to verify. Discovery reports qualifying publication evidence without pulling the image.

```sh
handy images discover --lab LAB_ID --service SERVICE_ID --source SOURCE_ID --commit COMMIT_SHA --json
handy endpoints list --json
handy endpoints inspect --endpoint ENDPOINT_ID --json
handy endpoints observe --endpoint ENDPOINT_ID --json
```

Endpoint observation sends a bounded HEAD request to the approved scheme, host, port and path. The result contains the status code and timing. Redirects, credentials and response bodies stay outside the observation.

Use `handy images build preview --file BUILD_INPUT.json --json` to review an exact local build. The input identifies the lab, service, approved worktree binding and current session, plus the exact commit and bounded offline recipe. The output includes the recipe and archive digests, platform and resource limits. Review the exact inputs and approve the build separately in the desktop.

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
