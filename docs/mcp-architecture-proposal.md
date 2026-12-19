# Handy MCP Architecture Proposal

> **Historical proposal.** For the current seven phases, CLI design and implementation checkpoints, start with the [Handy development plan](DEVELOPMENT_PLAN.md). The baseline findings and three-stage sequence below describe the original review.

Keep the tray-running desktop application as Handy's sole runtime owner. Extend the existing implementation so agents and the desktop UI share configuration, service management, ownership, status and logs. A separate daemon is unnecessary for this design.

The existing implementation provides these foundations:

- [model.rs](../src-tauri/src/model.rs) validates projects, commands, nested groups and group cycles. Groups already appear as recipes in the UI.
- [store.rs](../src-tauri/src/store.rs) provides versioned JSON persistence, backups and recovery.
- [runtime.rs](../src-tauri/src/runtime.rs) manages process trees, external status checks, shared group ownership and sequence-numbered logs capped at 32 MiB.
- [detector.rs](../src-tauri/src/detector.rs) detects package scripts and Compose files, but represents Compose as shell commands rather than individual typed services.

The main extensions are application rules currently embedded in [Tauri handlers](../src-tauri/src/lib.rs), direct Tauri event emission from the runtime, and missing configuration subscriptions in [the UI](../src/App.tsx). Individual command stops currently bypass shared ownership. Startup uses unordered command sets and cannot report readiness or partial failures adequately. Runtime entries keyed only by command ID also prevent isolated instances.

The proposed architecture is:

```mermaid
flowchart LR
    UI[Desktop UI] --> T[Tauri commands]
    Agent --> Bridge["handy mcp: stdio forwarding"]
    Bridge -->|Protected local IPC| MCP["MCP handlers inside desktop"]
    T --> App[Shared application layer]
    MCP --> App
    App --> Store[Existing configuration store]
    App --> Runtime[Existing runtime manager]
```

Extract a `HandyApplication` layer that owns configuration transactions, operation coordination, ownership, snapshots and events. Both adapters call it. Extend the existing runtime manager with execution backends; configuration writes remain exclusively behind the application layer.

Use the [official Rust MCP SDK](https://github.com/modelcontextprotocol/rust-sdk). The `handy mcp` forwarding mode connects through a Unix socket or Windows named pipe with user-restricted permissions and revocable client credentials. It never initializes a runtime or edits configuration. If the desktop is unavailable, it returns `HANDY_UNAVAILABLE`. An OS-held exclusive lock prevents duplicate owners before configuration or process initialization.

Every operation records its initiator, operation ID, resolved execution settings, progress and per-service results. One versioned event stream updates the UI and MCP snapshots. Configuration revisions reject stale edits; coordinated lifecycle operations prevent start, stop and edit races. Ownership belongs to recipe activations, with actor attribution recorded separately. Stopping an individual service must respect recipe ownership and report when another activation still requires it.

For compatibility, phase one retains the current schema, IDs, commands, groups, detection and backup behavior. Later changes use explicit, backed-up migrations. Existing status commands remain liveness checks; health stays `unknown` until a defined probe succeeds. Preserve legacy shell text locally, but omit it from agent views and exports when safe sanitization cannot be established. Existing configured stop commands remain supported; services declared as remote dependencies have no Handy-owned lifecycle. Port matching never establishes process ownership.

Phase one uses the following explicit operation contracts:

- Every accepted run has a unique activation ID. A caller supplies a UUID request key and the runtime session ID obtained from a fresh snapshot. Identical retries return the original operation and activation; reusing a key for different arguments is a conflict. Receipts are recorded before work is queued. Transport disconnects and MCP cancellation never release activations. Stopping uses an explicit activation ID; the desktop can release any activation, while target-level stop releases only desktop activations and reports services retained by other owners.
- Start and stop return an operation ID promptly, before subprocess or status checks. Future explicit restart and switch operations use the same durable receipt, idempotency and progress contract; phase one exposes start and stop only. Progress and terminal per-service outcomes are queryable by operation ID or request key. A client that loses a response retries the same key. Accepted operations outlive their connection. A durable receipt journal preserves retry outcomes across restarts; incomplete operations become interrupted and require reconciliation, never automatic replay. Reaching the receipt threshold rejects new starts while continuing to accept and durably record stops and releases, without forgetting retry keys.
- Each execution captures a private immutable environment, command and working directory. Phase one freezes the desktop's inherited environment; per-service settings and credential-reference bindings remain deferred. Future resolution happens per service instance, never by mutating Handy's global environment. Switching a worktree or approved cloud binding replaces execution settings only for the selected service instance; unrelated running instances retain their captured environment and credential references. Secret values remain private execution data and are redacted from logs, errors and agent projections. Legacy shell text is withheld from MCP snapshots.
- Snapshots carry a runtime session ID and monotonic revision. Events invalidate cached state; reconnect, focus, periodic reconciliation and missed events trigger a fresh snapshot. Log cursors include the runtime session and detect clearing or eviction. After restart, prior activation ownership is not restored from PIDs or ports. Status checks can observe surviving services as external; only live child controls establish process ownership. Explicit configured cleanup remains possible, but observing a service never authorizes terminating it.

The delivery plan has three phases:

1. **Shared-runtime MCP inspection and operation.** Extract the application layer and event abstraction. Add singleton enforcement, local connection controls, project/service/recipe listing, sanitized effective configuration, start/stop, health inspection and bounded cursor-based logs. Cursors include a runtime-session identifier and report eviction or clearing. Bound both returned entries and bytes, and redact sensitive values before publishing logs. Separate lifecycle from health so `starting`, `running`, `healthy`, `failed` and `stopped` remain distinguishable. Correct shared ownership for individual stops and return structured partial results. Show active recipes, initiators, progress and errors in the UI.

2. **Definition editing and bindings.** Add inspect, create, validate and update through the same transactions, extending groups into recipes that select services and bindings. Creating or updating a definition never executes it. Separate portable definitions from machine-specific paths and credential references. Support APIs, UIs, workers and databases independently through worktree commands, pinned image/Compose services and inspect-only remote endpoints. Keep lab definitions, fixtures and persistent data outside application checkouts. Record each application's absolute worktree path, Git revision and dirty state. Reject changes to active execution settings except through explicit restart or switch operations affecting that application while leaving unrelated services running. Approved AWS/Azure development resources are selected through application-supported settings. Credential values are excluded from recipes, exports and agent-visible snapshots; cloud resource mutation and remote identity changes are outside automatic Handy operations. Configuration changes appear immediately in the UI, and stale edits are rejected.

3. **Dependency readiness, isolation and portability.** Add dependency-cycle validation, ordered startup, bounded readiness deadlines and dependency-aware stopping. Retain shared services until their final owner releases them, and preserve accurate ownership after partial failures. Introduce instance-specific ports, Compose project names, volumes, temporary directories and test-resource prefixes, with binding and port conflict checks before startup. Show execution mode, worktree/revision or image, endpoint, ports, health and logs in the UI. Ordinary stop preserves data; destructive removal explicitly targets Handy-owned resources. Export portable recipes without credentials or personal absolute paths. Import presents proposed changes and missing local bindings, validates compatibility, and applies definitions without starting services.

Each phase includes UI/MCP consistency and concurrency tests. Final acceptance covers configuration migration, startup failures, worktree switching, shared dependencies, port and binding conflicts, log bounds and redaction, and cleanup boundaries. Demonstrate a mixed lab with worktree applications, pinned containers and a remote dependency, with two recipes sharing a service. Stopping recipe A must leave recipe B and their shared dependency running. Manual and agent operations follow the same application rules.

Handy remains general-purpose. Kainam-specific commands, grants and fixtures belong in lab definitions.

Baseline verification passed: three frontend tests and three portable Rust model tests. Native runtime tests were not run during the architecture review. Phase one is authorized; bindings, isolated labs, dependency orchestration and import/export remain deferred for review of the working slice.
