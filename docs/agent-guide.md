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
