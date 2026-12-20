# Handy MCP Phase One

The desktop application is the sole runtime owner. Tauri commands and MCP handlers call `HandyApplication`, which coordinates the existing configuration store and process manager. This slice provides inspection, start, stop, operation tracking and bounded logs. Definition editing over MCP, bindings, cloud settings, dependency readiness, isolated labs and import/export are deferred.

Run Handy normally, then select **Enable MCP** in the desktop application. Closing the window leaves Handy and its services in the tray. Quitting Handy disables MCP and shuts down processes it owns. MCP access is disabled after every desktop restart.

Configure a local MCP client to launch the installed Handy executable in forwarding mode:

```json
{
  "mcpServers": {
    "handy": {
      "command": "/absolute/path/to/handy",
      "args": ["mcp"]
    }
  }
}
```

The desktop shows the connection file path. If the client cannot discover the default application data directory, use `args: ["mcp", "--connection", "/absolute/path/to/connection.json"]`. Windows paths must be escaped as required by JSON. The connection file stays on the machine; its token is not passed as an MCP tool argument.

Forwarding mode opens an authenticated local socket or named pipe to the already running desktop. It never opens the configuration store or constructs a process manager. Missing, disabled or unavailable Handy instances produce `HANDY_UNAVAILABLE` on stderr and a nonzero exit. The desktop holds an exclusive OS lock before loading configuration. Unix IPC directories and sockets are restricted to the current user, with peer UID verification. Windows uses an owner-restricted named pipe that rejects remote connections and a restricted credential directory. **Disable access** revokes existing clients and clears saved automation grants. **Rotate access** replaces the credential and keeps the owner's grants. Agents must reconnect after rotation or reopening Handy. All authenticated local clients have inspection and lifecycle access, and attribution identifies their server-assigned connection session. See [agent control](agent-control.md#access) for the current access model.

Available tools:

| Tool | Behavior |
| --- | --- |
| `handy_snapshot` | Fresh configuration, lifecycle, ownership, activations and operation history, with runtime session and revision |
| `handy_list_projects` | Saved projects |
| `handy_list_services` | Service definitions, runtime entries and activations |
| `handy_list_recipes` | Existing groups as recipes |
| `handy_effective_config` | Sanitized configuration and runtime; legacy shell text and environment values are withheld |
| `handy_health` | Lifecycle and ownership; health remains unknown without a readiness probe |
| `handy_start` | Acquire an activation and enqueue startup |
| `handy_stop` | Release an explicit activation and enqueue stopping |
| `handy_operation` | Query an operation by operation ID or original request UUID |
| `handy_logs` | Redacted, filtered, bounded log pages with a cursor |

Read `handy_snapshot` first. Submit a start with its `sessionId` and a new UUID that is reused for retries:

```json
{
  "requestId": "613b9118-5c86-432c-a742-46a05d337980",
  "expectedSessionId": "sessionId from handy_snapshot",
  "target": { "kind": "group", "id": "an existing group ID" }
}
```

Targets can be `project`, `command` or `group`. The response contains the operation `id`, an `activationId`, `requestId`, initiator and queued state. Subprocess and status checks run afterward, in accepted order. Query `handy_operation` with `{ "id": "operation ID or original request UUID" }` to obtain progress and per-service results. Operation states are `queued`, `running`, `succeeded`, `partial`, `failed` and `interrupted`. Launch acknowledgement establishes process startup, not readiness; later process exits remain visible in the authoritative runtime snapshot. Dependency readiness is deferred.

An identical retry returns the original operation and activation. Reusing a key for different arguments returns `IDEMPOTENCY_CONFLICT`. A timeout or disconnected connection never cancels accepted work or releases acquisitions. Distinct request keys intentionally acquire distinct activations, while the runtime deduplicates the underlying process. Agents reconnecting with a new connection session can inspect and explicitly release earlier activation IDs.

Stop with:

```json
{
  "requestId": "7e2ece6a-13fa-4f73-b1ee-90c9a41556f4",
  "expectedSessionId": "sessionId from handy_snapshot",
  "activationId": "activationId from the start receipt"
}
```

A stop releases only that activation. Results distinguish stopped services from services retained by another activation. A failed stop retains the activation for inspection and retry. Releasing an already released activation is harmless. The desktop's activation panel can explicitly release either a desktop or agent activation. Recipe and project stop controls release a matching desktop acquisition; individual stop controls respect every recipe owner. Explicit configured cleanup of an externally observed service remains available through desktop target controls, while ordinary activation release preserves externally owned services.

Receipts are durably recorded in a separate `operations.v1.json` sidecar before execution. Existing `config.v1.json` definitions, IDs and backup recovery are preserved. The receipt journal stores IDs, attribution and sanitized outcomes, without environments or shell commands. At 4,096 receipts, new starts are rejected rather than silently forgetting retry keys. Stops and releases remain available and their receipts are durably recorded beyond this threshold, preserving cleanup retries and shared ownership. The threshold limits new acquisitions; it is not a hard size limit on cleanup history. Journal compaction is outside this slice.

After a runtime restart, pending operations become `interrupted`, old activations lose ownership, and retrying an old accepted request returns its original receipt without replaying execution. New work requires the new runtime session ID. Status commands can observe surviving services as externally owned; persisted PIDs, names and matching ports never grant process control. Services without status checks cannot be rediscovered automatically. The desktop shows managed versus external running services and does not infer readiness from liveness.

Every execution uses a private copy of the frozen inherited environment. Start, status and stop commands use the same captured settings. Changing definitions cannot mutate the environment of running services, and execution settings cannot be changed while acquired or running. Per-service environment overrides and credential-reference bindings are not implemented in this slice. Sensitive inherited values and common credential formats are redacted before log storage; resolved environment values are never serialized into snapshots or receipts. Legacy shell text is withheld from MCP snapshots rather than being treated as safely portable configuration. Routing IDs, protocol UUIDs and status values remain intact even when they happen to match a sensitive value. A requested operation or projection that contains a legacy identifier with credential syntax or control characters is refused with `UNSAFE_IDENTIFIER`; repair the identifier in Handy. Historical unsafe identifiers can prevent a full snapshot even after a definition is repaired, but unrelated safe operations remain available. User-defined start and cleanup commands can have destructive side effects.

The UI refreshes from an authoritative snapshot after change notifications, reconnect, focus and periodic reconciliation. Notifications invalidate cached data rather than serving as the only copy of state. Snapshot session IDs distinguish desktop restarts. Configuration revisions reject stale editor saves. Log pages are read independently of snapshots:

```json
{
  "commandId": "optional service ID",
  "cursor": { "sessionId": "runtime session ID", "sequence": 42 },
  "maxEntries": 200,
  "maxBytes": 262144
}
```

Omit `cursor` for the first page and pass back the returned cursor afterward. Limits are 1–1,000 entries and 1,024–1,048,576 bytes. `hasMore` requests another page, `gap` identifies cleared or evicted history, and `reset` identifies a different runtime session. Oversized input lines are omitted with a marker to keep reading bounded without splitting secrets; large retained entries can be truncated to fit a response. The limit measures the serialized page, including escaping, cursor and metadata; `LOG_BUDGET_TOO_SMALL` means the entry metadata and truncation marker cannot fit. MCP transport envelopes can be larger than the page because the SDK may include both structured and textual results. Handy adds no volume or directory removal to stop operations; configured shell cleanup retains its existing behavior.

Run the review checks with:

```sh
pnpm build
pnpm test:frontend
pnpm test:core
```

The core checks require no desktop libraries. CI additionally runs native desktop tests and packaging on Linux, macOS and Windows.

The integration test `ui_and_real_mcp_share_services_and_preserve_two_recipe_owners_after_disconnect` uses a real MCP connection and the same application entry points as the desktop adapter. It starts a desktop recipe containing API and database commands, starts an agent recipe containing worker and the same database, retries the MCP start, and compares both snapshots. It verifies that the database was launched once, disconnecting releases nothing, releasing the desktop recipe stops only its API, and reconnecting can explicitly release the remaining agent activation. Other tests cover concurrent retries, slow operations, partial launch failures, stale edits, restart receipts, external ownership, unchanged v1 persistence, access revocation, credential redaction, oversized lines and log cursors.

For manual review, create those two recipes in Handy, start one from the UI and the other through MCP, inspect the activation panel and `handy_snapshot`, then release each activation in turn. The shared database must remain running until the final owner releases it.

Checkpoint verification passed: 31 Rust core tests, four frontend tests, the frontend production build, Rust and frontend formatting checks, Linux Tauri compilation and RPM packaging. The capacity regression fills the receipt journal, releases a UI recipe and then a real MCP recipe, verifies shared-service retention, and checks durable retry receipts beyond the start-admission threshold. The forwarding executable was also run against an absent connection and returned `HANDY_UNAVAILABLE` with exit status 1.

The [packaged desktop smoke test](packaged-mcp-smoke.md) passed using the extracted RPM, native UI controls and a real MCP client sharing two recipes. Screenshots and matching snapshots show all services running, the shared service retained after the UI release, and all services stopped after the final MCP release. Retry, reconnect, bounded/redacted logs and saved configuration after a clean tray quit/reopen also passed. Desktop compilation used native development packages extracted into a temporary directory without installing system packages. Packaged execution on macOS and Windows was not performed.
